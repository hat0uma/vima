use gui_core::{
    config::ConnectionTarget,
    grid::GridManager,
    protocol::{RedrawEvent, parse_redraw_params},
    rpc::{RpcClient, RpcIncoming, connect},
};
use gui_platform::{DpiScale, MockFontMetrics};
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
    let mut grids = GridManager::new(Default::default(), true);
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
            if !grids.apply_event(e, &mut MockFontMetrics, 10., DpiScale::DEFAULT) {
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
