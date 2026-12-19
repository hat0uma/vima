//! Decoding of runtime-lua RPC traffic and the Lua snippets the host runs.
//!
//! Method names and payload keys mirror `runtime-lua/lua/vima/*.lua`
//! verbatim. Every payload carries the connection `generation` it was sent
//! for; anything else is dropped by the session.

use gui_platform::BrowserId;
use rmpv::Value;

use crate::rpc::decode_nvim_ext_id;

/// Notifications handled by [`crate::grid::GridManager::apply_lua_notification`].
pub const GRID_METHODS: [&str; 3] = ["vima_grid_snapshot", "vima_win_meta", "vima_win_closed"];

#[derive(Clone, Debug, PartialEq)]
pub enum LuaMessage {
    /// Window metadata that picks each grid's font, passed to the grid
    /// manager unchanged.
    Grid {
        method: String,
        payload: Value,
    },
    /// Whether this Neovim takes automatic cell widths
    /// (`has('term_ignore_cellwidths')`).
    CellWidths {
        generation: u64,
        supported: bool,
    },
    /// `require('vima.cellwidths').apply()` finished the widths sent as `seq`.
    CellWidthsApplied {
        generation: u64,
        seq: u64,
        error: Option<String>,
    },
    MulticursorInit {
        generation: u64,
        tracking: u64,
        visual: u64,
    },
    Multicursor {
        generation: u64,
        windows: Vec<MulticursorWindow>,
    },
    ModeChanged {
        generation: u64,
        old_mode: String,
        new_mode: String,
    },
    WindowDetach {
        generation: u64,
        winid: i64,
        width: Option<u32>,
        height: Option<u32>,
    },
    WindowReattach {
        generation: u64,
        winid: i64,
    },
    /// `rpcrequest(chan, 'vima_browser_cmd', {generation, op, id, opts})`.
    BrowserCmd {
        generation: u64,
        op: String,
        id: Option<BrowserId>,
        opts: Value,
    },
}

impl LuaMessage {
    pub fn generation(&self) -> Option<u64> {
        match self {
            Self::Grid { payload, .. } => payload["generation"].as_u64(),
            Self::CellWidths { generation, .. }
            | Self::CellWidthsApplied { generation, .. }
            | Self::MulticursorInit { generation, .. }
            | Self::Multicursor { generation, .. }
            | Self::ModeChanged { generation, .. }
            | Self::WindowDetach { generation, .. }
            | Self::WindowReattach { generation, .. }
            | Self::BrowserCmd { generation, .. } => Some(*generation),
        }
    }
}

fn payload(params: &[Value]) -> Option<&Value> {
    params.first().filter(|p| p.is_map())
}

fn dimension(v: &Value) -> Option<u32> {
    v.as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0)
}

#[derive(Clone, Debug, PartialEq)]
pub struct MulticursorWindow {
    pub win: i64,
    pub total: u64,
    pub above: u64,
    pub below: u64,
    pub follow: bool,
    pub accent: Option<u32>,
    pub cursor_text: Option<u32>,
    /// Zero-based (row, column) cells relative to the window grid.
    pub points: Vec<(usize, usize)>,
}

fn multicursor_window(w: &Value, payload: &Value) -> Option<MulticursorWindow> {
    Some(MulticursorWindow {
        win: w["win"].as_i64()?,
        total: w["total"].as_u64()?,
        above: w["above"].as_u64()?,
        below: w["below"].as_u64()?,
        follow: w["follow"].as_bool()?,
        accent: payload["accent"].as_u64().and_then(|v| v.try_into().ok()),
        cursor_text: payload["cursor_text"]
            .as_u64()
            .and_then(|v| v.try_into().ok()),
        points: w["points"]
            .as_array()?
            .iter()
            .filter_map(|p| {
                Some((
                    p[0].as_u64()?.try_into().ok()?,
                    p[1].as_u64()?.try_into().ok()?,
                ))
            })
            .collect(),
    })
}

/// Decode a Lua `rpcnotify`. Unknown methods return `None`.
pub fn decode_lua_notification(method: &str, params: &[Value]) -> Option<LuaMessage> {
    let p = payload(params)?;
    let generation = p["generation"].as_u64();
    Some(match method {
        m if GRID_METHODS.contains(&m) => LuaMessage::Grid {
            method: m.to_owned(),
            payload: p.clone(),
        },
        "vima_cellwidths" => LuaMessage::CellWidths {
            generation: generation?,
            supported: p["supported"].as_bool()?,
        },
        "vima_cellwidths_applied" => LuaMessage::CellWidthsApplied {
            generation: generation?,
            seq: p["seq"].as_u64()?,
            error: p["error"].as_str().map(str::to_owned),
        },
        "vima_multicursor_init" => LuaMessage::MulticursorInit {
            generation: generation?,
            tracking: p["tracking"].as_u64()?,
            visual: p["visual"].as_u64()?,
        },
        "vima_multicursor" => LuaMessage::Multicursor {
            generation: generation?,
            windows: p["windows"]
                .as_array()?
                .iter()
                .map(|w| multicursor_window(w, p))
                .collect::<Option<_>>()?,
        },
        "vima_mode_changed" => LuaMessage::ModeChanged {
            generation: generation?,
            old_mode: p["old_mode"].as_str().unwrap_or_default().to_owned(),
            new_mode: p["new_mode"].as_str()?.to_owned(),
        },
        "vima_window_detach" => LuaMessage::WindowDetach {
            generation: generation?,
            winid: decode_nvim_ext_id(&p["winid"])?,
            width: dimension(&p["width"]),
            height: dimension(&p["height"]),
        },
        "vima_window_reattach" => LuaMessage::WindowReattach {
            generation: generation?,
            winid: decode_nvim_ext_id(&p["winid"])?,
        },
        _ => return None,
    })
}

/// Decode a Lua `rpcrequest`. Unknown methods return `None` and must be
/// answered with an error so Lua never blocks.
pub fn decode_lua_request(method: &str, params: &[Value]) -> Option<LuaMessage> {
    match method {
        "vima_browser_cmd" => {
            let p = payload(params)?;
            Some(LuaMessage::BrowserCmd {
                generation: p["generation"].as_u64()?,
                op: p["op"].as_str()?.to_owned(),
                id: p["id"].as_u64().map(BrowserId),
                opts: match &p["opts"] {
                    Value::Nil => Value::Map(Vec::new()),
                    opts => opts.clone(),
                },
            })
        }
        _ => None,
    }
}

/// Lua module sources embedded for connections whose server cannot read the
/// local runtime-lua directory (WSL, SSH, an existing server).
pub const EMBEDDED_MODULES: [(&str, &str); 6] = [
    (
        "vima",
        include_str!("../../../../runtime-lua/lua/vima/init.lua"),
    ),
    (
        "vima.browser",
        include_str!("../../../../runtime-lua/lua/vima/browser.lua"),
    ),
    (
        "vima.cellwidths",
        include_str!("../../../../runtime-lua/lua/vima/cellwidths.lua"),
    ),
    (
        "vima.grid",
        include_str!("../../../../runtime-lua/lua/vima/grid.lua"),
    ),
    (
        "vima.mcursor",
        include_str!("../../../../runtime-lua/lua/vima/mcursor.lua"),
    ),
    (
        "vima.window",
        include_str!("../../../../runtime-lua/lua/vima/window.lua"),
    ),
];

/// `nvim_exec_lua` code that registers the SDK through `package.preload`, but
/// only when `require('vima')` fails on the server. Called with the module
/// table from [`embedded_modules_arg`]. Existing modules are never replaced.
pub fn embedded_lua_bootstrap_script() -> &'static str {
    r#"local modules = ...
if pcall(require, 'vima') then return false end
for name, source in pairs(modules) do
  if package.loaded[name] == nil then
    package.preload[name] = function()
      return assert(loadstring(source, '@vima-embedded/' .. name))()
    end
  end
end
return true"#
}

pub fn embedded_modules_arg() -> Value {
    Value::Map(
        EMBEDDED_MODULES
            .iter()
            .map(|(name, source)| ((*name).into(), (*source).into()))
            .collect(),
    )
}

/// Capabilities passed to `vima._attach`.
pub fn attach_caps(browser_allowed: bool, is_remote: bool) -> Value {
    Value::Map(vec![
        ("browser_allowed".into(), browser_allowed.into()),
        ("is_remote".into(), is_remote.into()),
        ("platform".into(), "windows".into()),
    ])
}

/// `nvim_exec_lua` code for `vima._attach(chan_id, generation, caps)`. When
/// `bootstrap` is set the preload modules arrive as the 4th argument and are
/// registered only if the SDK is missing.
pub fn attach_script(bootstrap: bool) -> String {
    let mut script = String::from("local chan, gen, caps, modules = ...\n");
    if bootstrap {
        script.push_str(&format!(
            "(function(...)\n{}\nend)(modules)\n",
            embedded_lua_bootstrap_script()
        ));
    }
    script.push_str(
        "local ok, vima = pcall(require, 'vima')\n\
         if not ok then return false end\n\
         vima._attach(chan, gen, caps)\n\
         return true",
    );
    script
}

pub fn attach_args(chan_id: u64, generation: u64, caps: Value, bootstrap: bool) -> Vec<Value> {
    let mut args = vec![chan_id.into(), generation.into(), caps];
    if bootstrap {
        args.push(embedded_modules_arg());
    }
    vec![attach_script(bootstrap).into(), Value::Array(args)]
}

pub fn multicursor_start_call(generation: u64) -> Vec<Value> {
    vec![
        "require('vima.mcursor').start(...)".into(),
        Value::Array(vec![generation.into()]),
    ]
}

/// `nvim_exec_lua` params for `require('vima.cellwidths').apply()`: give the
/// `wide` code point ranges two cells, below the user's own entries.
pub fn cellwidths_apply_call(generation: u64, seq: u64, wide: &[(u32, u32)]) -> Vec<Value> {
    let ranges = wide
        .iter()
        .map(|&(first, last)| Value::Array(vec![first.into(), last.into()]))
        .collect();
    vec![
        "require('vima.cellwidths').apply(...)".into(),
        Value::Array(vec![generation.into(), seq.into(), Value::Array(ranges)]),
    ]
}

/// `nvim_exec_lua` params delivering one browser event.
pub fn browser_event_call(payload: Value) -> Vec<Value> {
    vec![
        "return require('vima.browser')._on_event(...)".into(),
        Value::Array(vec![payload]),
    ]
}

/// `nvim_exec_lua` params delivering one `eval_js` result.
pub fn browser_eval_result_call(payload: Value) -> Vec<Value> {
    vec![
        "return require('vima.browser')._on_eval_result(...)".into(),
        Value::Array(vec![payload]),
    ]
}

/// `nvim_exec_lua` params delivering one link-hint collection result.
pub fn browser_hints_collected_call(payload: Value) -> Vec<Value> {
    vec![
        "return require('vima.browser')._on_hints_collected(...)".into(),
        Value::Array(vec![payload]),
    ]
}

/// `nvim_exec_lua` params for `require('vima.window').externalize`. Returns
/// `{ ok, error, winid }`.
pub fn window_externalize_call(winid: i64, width: Option<u32>, height: Option<u32>) -> Vec<Value> {
    let mut opts = Vec::new();
    if let Some(w) = width {
        opts.push(("width".into(), w.into()));
    }
    if let Some(h) = height {
        opts.push(("height".into(), h.into()));
    }
    vec![
        "local winid, opts = ...\n\
         local res = require('vima.window').externalize(winid, opts)\n\
         return { ok = res.ok == true, error = res.error, winid = res.winid }"
            .into(),
        Value::Array(vec![winid.into(), Value::Map(opts)]),
    ]
}

/// `nvim_exec_lua` params for `require('vima.window').reattach`. Returns
/// `{ ok, error }`; a failure leaves the external window untouched.
pub fn window_reattach_call(winid: i64) -> Vec<Value> {
    vec![
        "local ok, err = require('vima.window').reattach(...)\n\
         return { ok = ok == true, error = err }"
            .into(),
        Value::Array(vec![winid.into()]),
    ]
}

/// Interpret a `{ ok, error }` table returned by the window helpers.
pub fn lua_result(value: &Value) -> Result<(), String> {
    if value["ok"].as_bool() == Some(true) {
        Ok(())
    } else {
        Err(value["error"]
            .as_str()
            .unwrap_or("operation failed")
            .to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::encode_win_handle;

    fn table(entries: Vec<(&str, Value)>) -> Vec<Value> {
        vec![Value::Map(
            entries.into_iter().map(|(k, v)| (k.into(), v)).collect(),
        )]
    }

    #[test]
    fn decodes_every_sdk_notification() {
        for method in GRID_METHODS {
            let msg =
                decode_lua_notification(method, &table(vec![("generation", 3.into())])).unwrap();
            assert!(matches!(&msg, LuaMessage::Grid { method: m, .. } if m == method));
            assert_eq!(msg.generation(), Some(3));
        }
        assert_eq!(
            decode_lua_notification(
                "vima_mode_changed",
                &table(vec![
                    ("generation", 2.into()),
                    ("old_mode", "i".into()),
                    ("new_mode", "n".into())
                ])
            ),
            Some(LuaMessage::ModeChanged {
                generation: 2,
                old_mode: "i".into(),
                new_mode: "n".into()
            })
        );
        assert_eq!(
            decode_lua_notification(
                "vima_window_detach",
                &table(vec![
                    ("generation", 1.into()),
                    ("winid", encode_win_handle(1001)),
                    ("width", 40.into())
                ])
            ),
            Some(LuaMessage::WindowDetach {
                generation: 1,
                winid: 1001,
                width: Some(40),
                height: None
            })
        );
        assert_eq!(
            decode_lua_notification(
                "vima_window_reattach",
                &table(vec![("generation", 1.into()), ("winid", 1002.into())])
            ),
            Some(LuaMessage::WindowReattach {
                generation: 1,
                winid: 1002
            })
        );
        assert_eq!(
            decode_lua_notification("vima_window_reattach", &table(vec![])),
            None
        );
        assert_eq!(
            decode_lua_notification(
                "vima_cellwidths",
                &table(vec![("generation", 4.into()), ("supported", true.into())])
            ),
            Some(LuaMessage::CellWidths {
                generation: 4,
                supported: true
            })
        );
        assert_eq!(
            decode_lua_notification("vima_cellwidths", &table(vec![("generation", 4.into())])),
            None
        );
        assert_eq!(
            decode_lua_notification(
                "vima_cellwidths_applied",
                &table(vec![
                    ("generation", 4.into()),
                    ("seq", 2.into()),
                    ("error", "E835".into())
                ])
            ),
            Some(LuaMessage::CellWidthsApplied {
                generation: 4,
                seq: 2,
                error: Some("E835".into())
            })
        );
        assert_eq!(decode_lua_notification("other", &table(vec![])), None);
        assert_eq!(decode_lua_notification("vima_win_meta", &[]), None);
    }

    #[test]
    fn decodes_browser_requests() {
        let msg = decode_lua_request(
            "vima_browser_cmd",
            &table(vec![
                ("generation", 1.into()),
                ("op", "open".into()),
                (
                    "opts",
                    Value::Map(vec![("url".into(), "https://e.x".into())]),
                ),
            ]),
        )
        .unwrap();
        assert!(
            matches!(&msg, LuaMessage::BrowserCmd { op, id: None, opts, .. }
            if op == "open" && opts["url"] == Value::from("https://e.x"))
        );
        let msg = decode_lua_request(
            "vima_browser_cmd",
            &table(vec![
                ("generation", 1.into()),
                ("op", "close".into()),
                ("id", 4.into()),
            ]),
        )
        .unwrap();
        assert!(
            matches!(msg, LuaMessage::BrowserCmd { id: Some(BrowserId(4)), opts: Value::Map(m), .. } if m.is_empty())
        );
        assert_eq!(decode_lua_request("vima_browser_cmd", &table(vec![])), None);
        assert_eq!(decode_lua_request("unknown", &table(vec![])), None);
    }

    #[test]
    fn embedded_sdk_and_scripts() {
        let names: Vec<_> = EMBEDDED_MODULES.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            names,
            [
                "vima",
                "vima.browser",
                "vima.cellwidths",
                "vima.grid",
                "vima.mcursor",
                "vima.window"
            ]
        );
        let call = cellwidths_apply_call(3, 7, &[(0x2460, 0x2473), (0x203B, 0x203B)]);
        assert!(call[0].as_str().unwrap().contains("vima.cellwidths"));
        assert_eq!(
            call[1],
            Value::Array(vec![
                3.into(),
                7.into(),
                Value::Array(vec![
                    Value::Array(vec![0x2460.into(), 0x2473.into()]),
                    Value::Array(vec![0x203B.into(), 0x203B.into()]),
                ]),
            ])
        );
        assert!(EMBEDDED_MODULES[0].1.contains("function M._attach"));
        assert!(embedded_lua_bootstrap_script().contains("package.preload"));
        let args = attach_args(5, 2, attach_caps(false, true), true);
        assert!(
            args[0]
                .as_str()
                .unwrap()
                .contains("vima._attach(chan, gen, caps)")
        );
        let call = args[1].as_array().unwrap();
        assert_eq!(call[0], Value::from(5));
        assert_eq!(call[2]["browser_allowed"], Value::from(false));
        assert_eq!(call[2]["platform"], Value::from("windows"));
        assert!(call[3].is_map());
        assert_eq!(
            attach_args(5, 2, Value::Nil, false)[1]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            lua_result(&Value::Map(vec![("ok".into(), true.into())])),
            Ok(())
        );
        assert_eq!(
            lua_result(&Value::Map(vec![
                ("ok".into(), false.into()),
                ("error".into(), "nope".into())
            ])),
            Err("nope".into())
        );
    }
}
