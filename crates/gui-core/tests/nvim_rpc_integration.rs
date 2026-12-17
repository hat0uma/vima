use gui_core::{
    config::ConnectionTarget,
    grid::GridManager,
    protocol::{RedrawEvent, parse_redraw_params},
    rpc::{RpcClient, RpcIncoming, connect},
};
use rmpv::Value;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);

fn embedded() -> (RpcClient, Receiver<RpcIncoming>) {
    let stream = connect(
        &ConnectionTarget::default(),
        Some(("nvim".into(), vec!["--clean".into()])),
        None,
        None,
    )
    .unwrap();
    let (tx, rx) = mpsc::channel();
    (RpcClient::new(stream, 1, tx), rx)
}

#[cfg(windows)]
#[test]
fn live_named_pipe_request_after_idle_read() {
    let (owner, events) = embedded();
    let addr = owner
        .call("nvim_eval", vec!["v:servername".into()], TIMEOUT)
        .unwrap();
    let stream = gui_core::rpc::connect_named_pipe(addr.as_str().unwrap(), TIMEOUT).unwrap();
    let (tx, rx) = mpsc::channel();
    let client = RpcClient::new(stream, 2, tx);
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(
        client
            .call("nvim_eval", vec!["6 * 7".into()], TIMEOUT)
            .unwrap(),
        Value::from(42)
    );
    client.shutdown();
    assert!(matches!(
        rx.recv_timeout(TIMEOUT),
        Ok(RpcIncoming::Closed { generation: 2, .. })
    ));
    quit(&owner, &events);
}

#[test]
fn lua_request_can_be_answered_during_an_outbound_call() {
    let (client, rx) = embedded();
    let info = client.call("nvim_get_api_info", vec![], TIMEOUT).unwrap();
    std::thread::scope(|scope| {
        let result = scope.spawn(|| {
            client.call(
                "nvim_exec_lua",
                vec![
                    "local chan = ...; return vim.rpcrequest(chan, 'vima_test', 42)".into(),
                    Value::Array(vec![info[0].clone()]),
                ],
                TIMEOUT,
            )
        });
        let RpcIncoming::Request {
            generation: 1,
            msgid,
            method,
            params,
        } = rx.recv_timeout(TIMEOUT).unwrap()
        else {
            panic!("expected a Lua request")
        };
        assert_eq!(method, "vima_test");
        assert_eq!(params, [Value::from(42)]);
        client.respond(msgid, Value::Nil, "ok".into()).unwrap();
        assert_eq!(result.join().unwrap().unwrap(), Value::from("ok"));
    });
    quit(&client, &rx);
}

fn quit(client: &RpcClient, rx: &Receiver<RpcIncoming>) {
    client.notify("nvim_command", vec!["qa!".into()]).unwrap();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let RpcIncoming::Closed { generation, error } = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
        {
            assert_eq!(generation, client.generation);
            assert_eq!(error, None);
            break;
        }
    }
    client.shutdown();
}

/// The first screen of a local Neovim must not wait behind a large reply
/// while startup Lua runs. Over a synchronous stdio pipe libuv wrote one chunk
/// per event-loop turn, so an early `nvim_get_api_info` (~32 KiB) held the
/// first `flush` back until the Lua below had finished.
#[cfg(windows)]
#[test]
fn first_flush_is_not_held_behind_an_early_reply() {
    let busy = |seconds: f64| {
        format!("local t = vim.uv.hrtime() while vim.uv.hrtime() - t < {seconds} * 1e9 do end")
    };
    let args = [
        "--clean".to_owned(),
        "--cmd".to_owned(),
        format!("lua {}", busy(0.3)),
        "--cmd".to_owned(),
        format!(
            "autocmd UIEnter * ++once lua vim.schedule(function() {} end)",
            busy(1.5)
        ),
    ];
    let stream = connect(
        &ConnectionTarget::default(),
        Some(("nvim".into(), args.map(Into::into).into())),
        None,
        None,
    )
    .unwrap();
    let (tx, rx) = mpsc::channel();
    let client = RpcClient::new(stream, 1, tx);
    let started = Instant::now();
    client
        .send_ui_attach(80, 24, vec![("ext_linegrid".into(), true.into())])
        .unwrap();
    let first_flush = std::thread::scope(|scope| {
        let reply = scope.spawn(|| client.call("nvim_get_api_info", vec![], TIMEOUT));
        let first_flush = loop {
            let event = rx.recv_timeout(TIMEOUT).unwrap();
            if let RpcIncoming::Notification { method, params, .. } = event
                && method == "redraw"
                && parse_redraw_params(&params)
                    .iter()
                    .any(|e| matches!(e, RedrawEvent::Flush))
            {
                break started.elapsed();
            }
        };
        assert!(reply.join().unwrap().is_ok());
        first_flush
    });
    // 0.3 s of startup Lua plus slack; the scheduled 1.5 s ends at ~1.8 s.
    assert!(
        first_flush < Duration::from_millis(1200),
        "first flush after {first_flush:?}"
    );
    quit(&client, &rx);
}

#[test]
fn embedded_multigrid_edits_reach_committed_rows() {
    let (client, rx) = embedded();
    let info = client.call("nvim_get_api_info", vec![], TIMEOUT).unwrap();
    assert!(info[0].as_u64().unwrap() > 0);
    assert!(info[1]["version"]["api_level"].as_u64().is_some());
    client
        .send_ui_attach(
            80,
            24,
            ["rgb", "ext_linegrid", "ext_multigrid", "ext_popupmenu"]
                .map(|key| (key.into(), true.into()))
                .into(),
        )
        .unwrap();
    let mut grids = GridManager::default();
    let mut resized = false;
    let mut styled = false;
    let mut line = false;
    let mut positioned = false;
    let mut sent = false;
    let deadline = Instant::now() + TIMEOUT;
    'receive: loop {
        let event = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        let RpcIncoming::Notification {
            generation: 1,
            method,
            params,
        } = event
        else {
            panic!("unexpected {event:?}")
        };
        if method != "redraw" {
            continue;
        }
        for e in parse_redraw_params(&params) {
            match &e {
                RedrawEvent::GridResize {
                    grid: 1,
                    width: 80,
                    height: 24,
                } => resized = true,
                RedrawEvent::HlAttrDefine { .. } => styled = true,
                RedrawEvent::GridLine { grid, .. } if *grid > 1 => line = true,
                RedrawEvent::WinPos { win, .. } if *win > 0 => positioned = true,
                _ => {}
            }
            if !grids.apply_event(e) {
                continue;
            }
            if !sent && resized && styled && line && positioned {
                let keys = "iHello<Esc>";
                let accepted = client
                    .call("nvim_input", vec![keys.into()], TIMEOUT)
                    .unwrap();
                assert_eq!(accepted.as_u64(), Some(keys.len() as u64));
                sent = true;
            } else if sent
                && grids.grids.values().any(|g| {
                    g.winid.is_some()
                        && (0..g.rows).any(|r| {
                            g.row(r)
                                .iter()
                                .map(|c| c.text.as_str())
                                .collect::<String>()
                                .contains("Hello")
                        })
                })
            {
                break 'receive;
            }
        }
    }
    quit(&client, &rx);
}
