use crate::{
    grid::{DefaultColors, HlAttr},
    rpc::decode_nvim_ext_id,
};
use rmpv::Value;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GridLineCell {
    pub text: String,
    pub hl_id: Option<u64>,
    pub repeat: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FloatAnchor {
    NW,
    NE,
    SW,
    SE,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModeInfo {
    pub name: String,
    pub short_name: String,
    pub cursor_shape: String,
    pub cell_percentage: u32,
    pub blinkwait: u32,
    pub blinkon: u32,
    pub blinkoff: u32,
    pub attr_id: u64,
    pub attr_id_lm: u64,
    pub mouse_shape: u64,
}

impl ModeInfo {
    /// Neovim disables blinking if any of the three guicursor times is zero.
    pub fn blinks(&self) -> bool {
        self.blinkwait > 0 && self.blinkon > 0 && self.blinkoff > 0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PopupmenuItem {
    pub word: String,
    pub kind: String,
    pub menu: String,
    pub info: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RedrawEvent {
    GridResize {
        grid: u64,
        width: u32,
        height: u32,
    },
    DefaultColorsSet {
        fg: u32,
        bg: u32,
        sp: u32,
    },
    HlAttrDefine {
        id: u64,
        attr: HlAttr,
    },
    HlGroupSet {
        name: String,
        hl_id: u64,
    },
    GridLine {
        grid: u64,
        row: u32,
        col_start: u32,
        cells: Vec<GridLineCell>,
        wrap: bool,
    },
    GridClear {
        grid: u64,
    },
    GridDestroy {
        grid: u64,
    },
    GridCursorGoto {
        grid: u64,
        row: u32,
        col: u32,
    },
    GridScroll {
        grid: u64,
        top: u32,
        bot: u32,
        left: u32,
        right: u32,
        rows: i32,
        cols: i32,
    },
    ModeInfoSet {
        cursor_style_enabled: bool,
        styles: Vec<ModeInfo>,
    },
    ModeChange {
        mode: String,
        mode_idx: usize,
    },
    OptionSet {
        name: String,
        value: Value,
    },
    WinPos {
        grid: u64,
        win: i64,
        start_row: u32,
        start_col: u32,
        width: u32,
        height: u32,
    },
    WinFloatPos {
        grid: u64,
        win: i64,
        anchor: FloatAnchor,
        anchor_grid: u64,
        anchor_row: f64,
        anchor_col: f64,
        mouse_enabled: bool,
        zindex: i64,
        compindex: i64,
        screen_row: i64,
        screen_col: i64,
    },
    WinExternalPos {
        grid: u64,
        win: i64,
    },
    WinHide {
        grid: u64,
    },
    WinClose {
        grid: u64,
    },
    MsgSetPos {
        grid: u64,
        row: u32,
        scrolled: bool,
        sep_char: String,
        zindex: i64,
        compindex: i64,
    },
    WinExtmark {
        namespace: u64,
    },
    WinViewport {
        grid: u64,
        win: i64,
        topline: u64,
        botline: u64,
        curline: u64,
        curcol: u64,
        line_count: u64,
        scroll_delta: i64,
    },
    PopupmenuShow {
        items: Vec<PopupmenuItem>,
        selected: i64,
        row: i64,
        col: i64,
        grid: u64,
    },
    PopupmenuSelect {
        selected: i64,
    },
    PopupmenuHide,
    Restart {
        listen_addr: String,
        chan_config: Value,
    },
    Flush,
}

fn number<T: TryFrom<u64>>(v: &Value) -> Option<T> {
    v.as_u64()?.try_into().ok()
}

fn parse_attr(v: &Value) -> Option<HlAttr> {
    v.as_map()?;
    let flag = |key: &str| v[key].as_bool().unwrap_or_default();
    Some(HlAttr {
        fg: number(&v["foreground"]),
        bg: number(&v["background"]),
        sp: number(&v["special"]),
        reverse: flag("reverse"),
        bold: flag("bold"),
        italic: flag("italic"),
        underline: flag("underline"),
        undercurl: flag("undercurl"),
        underdouble: flag("underdouble"),
        underdotted: flag("underdotted"),
        underdashed: flag("underdashed"),
        strikethrough: flag("strikethrough"),
        blend: number(&v["blend"]).unwrap_or_default(),
    })
}

fn parse_style(v: &Value) -> Option<ModeInfo> {
    v.as_map()?;
    let text = |key: &str| v[key].as_str().unwrap_or_default().to_owned();
    Some(ModeInfo {
        name: text("name"),
        short_name: text("short_name"),
        cursor_shape: text("cursor_shape"),
        cell_percentage: number(&v["cell_percentage"]).unwrap_or_default(),
        blinkwait: number(&v["blinkwait"]).unwrap_or_default(),
        blinkon: number(&v["blinkon"]).unwrap_or_default(),
        blinkoff: number(&v["blinkoff"]).unwrap_or_default(),
        attr_id: v["attr_id"].as_u64().unwrap_or_default(),
        attr_id_lm: v["attr_id_lm"].as_u64().unwrap_or_default(),
        mouse_shape: v["mouse_shape"].as_u64().unwrap_or_default(),
    })
}

fn parse_cell(v: &Value) -> Option<GridLineCell> {
    // Neovim may send zero-repeat cells (e.g. a trailing `[" ", 0, 0]`). They
    // cover no columns but still set the highlight carried to later cells;
    // rejecting them used to drop the whole grid_line (statusline, cmdline).
    let repeat = if v[2].is_nil() { 1 } else { number(&v[2])? };
    Some(GridLineCell {
        text: v[0].as_str()?.into(),
        hl_id: v[1].as_u64(),
        repeat,
    })
}

fn parse_item(v: &Value) -> Option<PopupmenuItem> {
    Some(PopupmenuItem {
        word: v[0].as_str()?.into(),
        kind: v[1].as_str()?.into(),
        menu: v[2].as_str()?.into(),
        info: v[3].as_str()?.into(),
    })
}

fn parse_event(name: &str, a: &Value) -> Option<RedrawEvent> {
    use RedrawEvent::*;
    let args = a.as_array()?;
    let grid = || a[0].as_u64();
    let win = || decode_nvim_ext_id(&a[1]);
    Some(match name {
        "grid_resize" => GridResize {
            grid: grid()?,
            width: number(&a[1])?,
            height: number(&a[2])?,
        },
        "default_colors_set" if args.len() >= 3 => {
            let d = DefaultColors::default();
            DefaultColorsSet {
                fg: number(&a[0]).unwrap_or(d.fg),
                bg: number(&a[1]).unwrap_or(d.bg),
                sp: number(&a[2]).unwrap_or(d.sp),
            }
        }
        "hl_attr_define" => HlAttrDefine {
            id: a[0].as_u64()?,
            attr: parse_attr(&a[1])?,
        },
        "hl_group_set" => HlGroupSet {
            name: a[0].as_str()?.into(),
            hl_id: a[1].as_u64()?,
        },
        "grid_line" => GridLine {
            grid: grid()?,
            row: number(&a[1])?,
            col_start: number(&a[2])?,
            cells: a[3]
                .as_array()?
                .iter()
                .map(parse_cell)
                .collect::<Option<_>>()?,
            wrap: a[4].as_bool().unwrap_or(false),
        },
        "grid_clear" => GridClear { grid: grid()? },
        "grid_destroy" => GridDestroy { grid: grid()? },
        "grid_cursor_goto" => GridCursorGoto {
            grid: grid()?,
            row: number(&a[1])?,
            col: number(&a[2])?,
        },
        "grid_scroll" => GridScroll {
            grid: grid()?,
            top: number(&a[1])?,
            bot: number(&a[2])?,
            left: number(&a[3])?,
            right: number(&a[4])?,
            rows: a[5].as_i64()?.try_into().ok()?,
            cols: a[6].as_i64()?.try_into().ok()?,
        },
        "mode_info_set" => ModeInfoSet {
            cursor_style_enabled: a[0].as_bool()?,
            styles: a[1]
                .as_array()?
                .iter()
                .map(parse_style)
                .collect::<Option<_>>()?,
        },
        "mode_change" => ModeChange {
            mode: a[0].as_str()?.into(),
            mode_idx: number(&a[1])?,
        },
        "option_set" => OptionSet {
            name: a[0].as_str()?.into(),
            value: args.get(1)?.clone(),
        },
        "win_pos" => WinPos {
            grid: grid()?,
            win: win()?,
            start_row: number(&a[2])?,
            start_col: number(&a[3])?,
            width: number(&a[4])?,
            height: number(&a[5])?,
        },
        "win_float_pos" => WinFloatPos {
            grid: grid()?,
            win: win()?,
            anchor: match a[2].as_str()? {
                "NW" => FloatAnchor::NW,
                "NE" => FloatAnchor::NE,
                "SW" => FloatAnchor::SW,
                "SE" => FloatAnchor::SE,
                _ => return None,
            },
            anchor_grid: a[3].as_u64()?,
            anchor_row: a[4].as_f64()?,
            anchor_col: a[5].as_f64()?,
            mouse_enabled: a[6].as_bool()?,
            zindex: a[7].as_i64().unwrap_or(50),
            compindex: a[8].as_i64().unwrap_or_default(),
            screen_row: a[9].as_i64().unwrap_or(-1),
            screen_col: a[10].as_i64().unwrap_or(-1),
        },
        "win_external_pos" => WinExternalPos {
            grid: grid()?,
            win: win()?,
        },
        "win_hide" => WinHide { grid: grid()? },
        "win_close" => WinClose { grid: grid()? },
        "msg_set_pos" if grid()? != 0 => MsgSetPos {
            grid: grid()?,
            row: number(&a[1])?,
            scrolled: a[2].as_bool()?,
            sep_char: a[3].as_str()?.into(),
            zindex: a[4].as_i64().unwrap_or(200),
            compindex: a[5].as_i64().unwrap_or_default(),
        },
        "win_extmark" if args.len() >= 6 => WinExtmark {
            namespace: a[2].as_u64()?,
        },
        "win_viewport" => WinViewport {
            grid: grid()?,
            win: win()?,
            topline: a[2].as_u64()?,
            botline: a[3].as_u64()?,
            curline: a[4].as_u64()?,
            curcol: a[5].as_u64()?,
            line_count: a[6].as_u64()?,
            scroll_delta: a[7].as_i64().unwrap_or_default(),
        },
        "popupmenu_show" => PopupmenuShow {
            items: a[0]
                .as_array()?
                .iter()
                .map(parse_item)
                .collect::<Option<_>>()?,
            selected: a[1].as_i64()?,
            row: a[2].as_i64()?,
            col: a[3].as_i64()?,
            // -1 is the command-line popup, outside the normal grid namespace.
            grid: match a[4].as_i64()? {
                -1 => u64::MAX,
                id => id.try_into().ok()?,
            },
        },
        "popupmenu_select" => PopupmenuSelect {
            selected: a[0].as_i64()?,
        },
        "popupmenu_hide" => PopupmenuHide,
        "restart" => Restart {
            listen_addr: a[0].as_str()?.into(),
            chan_config: args.get(1)?.clone(),
        },
        "flush" => Flush,
        _ => return None,
    })
}

/// Each group carries a name followed by one or more argument arrays. Skip
/// individual unknown or malformed calls without losing later groups or flushes.
pub fn parse_redraw_params(params: &[Value]) -> Vec<RedrawEvent> {
    let mut events = Vec::new();
    for group in params {
        let Some((name, calls)) = group.as_array().and_then(|g| g.split_first()) else {
            continue;
        };
        if let Some(name) = name.as_str() {
            events.extend(calls.iter().filter_map(|call| parse_event(name, call)));
        }
    }
    events
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::encode_win_handle;
    use RedrawEvent::*;

    fn group(name: &str, args: Vec<Value>) -> Value {
        Value::Array(vec![name.into(), Value::Array(args)])
    }

    #[test]
    fn batched_calls_skip_malformed_unknown_and_zero_message_grid() {
        let groups = [
            Value::Nil,
            group("future", vec![]),
            Value::Array(vec![
                "grid_resize".into(),
                Value::Array(vec![1.into(), (-1).into(), 2.into()]),
                Value::Array(vec![2.into(), 30.into(), 10.into()]),
                Value::Array(vec![3.into(), 20.into(), 10.into()]),
            ]),
            group(
                "msg_set_pos",
                vec![0.into(), 1.into(), false.into(), " ".into()],
            ),
            group(
                "grid_line",
                vec![
                    2.into(),
                    3.into(),
                    4.into(),
                    Value::Array(vec![
                        Value::Array(vec!["あ".into(), 7.into()]),
                        Value::Array(vec!["".into()]),
                        Value::Array(vec![" ".into(), 8.into(), 9.into()]),
                    ]),
                    true.into(),
                ],
            ),
            group("flush", vec![]),
        ];
        assert_eq!(
            parse_redraw_params(&groups),
            vec![
                GridResize {
                    grid: 2,
                    width: 30,
                    height: 10
                },
                GridResize {
                    grid: 3,
                    width: 20,
                    height: 10
                },
                GridLine {
                    grid: 2,
                    row: 3,
                    col_start: 4,
                    wrap: true,
                    cells: vec![
                        GridLineCell {
                            text: "あ".into(),
                            hl_id: Some(7),
                            repeat: 1
                        },
                        GridLineCell {
                            text: "".into(),
                            hl_id: None,
                            repeat: 1
                        },
                        GridLineCell {
                            text: " ".into(),
                            hl_id: Some(8),
                            repeat: 9
                        },
                    ]
                },
                Flush,
            ]
        );
    }

    /// Neovim 0.13 ends some grid_line calls with `[" ", 0, 0]` (zero repeat).
    /// The line must still apply; it used to be dropped, blanking the statusline.
    #[test]
    fn zero_repeat_cell_keeps_the_grid_line() {
        let groups = [group(
            "grid_line",
            vec![
                1.into(),
                10.into(),
                0.into(),
                Value::Array(vec![
                    Value::Array(vec!["H".into(), 46.into()]),
                    Value::Array(vec![" ".into(), 46.into(), 48.into()]),
                    Value::Array(vec![" ".into(), 0.into(), 0.into()]),
                ]),
                false.into(),
            ],
        )];
        let events = parse_redraw_params(&groups);
        let [
            GridLine {
                grid: 1,
                row: 10,
                cells,
                ..
            },
        ] = events.as_slice()
        else {
            panic!("grid_line dropped: {events:?}");
        };
        assert_eq!(cells.len(), 3);
        assert_eq!(cells[2].repeat, 0);
        assert_eq!(cells[2].hl_id, Some(0));
    }

    #[test]
    fn ext_handles_coordinates_and_restart_payload_are_preserved() {
        let config = Value::Map(vec![
            ("detach".into(), false.into()),
            ("future".into(), Value::Binary(vec![1, 2])),
        ]);
        let win = encode_win_handle(1003);
        let events = parse_redraw_params(&[
            group(
                "win_pos",
                vec![
                    2.into(),
                    win.clone(),
                    0.into(),
                    1.into(),
                    80.into(),
                    20.into(),
                ],
            ),
            group(
                "win_float_pos",
                vec![
                    2.into(),
                    win.clone(),
                    "SE".into(),
                    1.into(),
                    1.5.into(),
                    2.into(),
                    false.into(),
                    50.into(),
                    7.into(),
                    (-2).into(),
                    3.into(),
                ],
            ),
            group("win_external_pos", vec![2.into(), win.clone()]),
            group(
                "win_viewport",
                vec![
                    2.into(),
                    win,
                    1.into(),
                    2.into(),
                    1.into(),
                    0.into(),
                    3.into(),
                    (-1).into(),
                ],
            ),
            group(
                "msg_set_pos",
                vec![
                    3.into(),
                    1.into(),
                    true.into(),
                    "-".into(),
                    200.into(),
                    5.into(),
                ],
            ),
            group("restart", vec!["//./pipe/nvim.1.0".into(), config.clone()]),
        ]);
        assert!(matches!(&events[..], [
            WinPos { win:1003,.. }, WinFloatPos { win:1003, anchor:FloatAnchor::SE,anchor_row:1.5,anchor_col:2.,mouse_enabled:false,zindex:50,compindex:7,screen_row:-2,screen_col:3,.. },
            WinExternalPos {win:1003,..}, WinViewport {win:1003,scroll_delta:-1,..}, MsgSetPos {zindex:200,compindex:5,..},
            Restart { listen_addr, chan_config },
        ] if listen_addr == "//./pipe/nvim.1.0" && chan_config == &config));
    }

    #[test]
    fn highlights_modes_popup_and_scroll() {
        let events = parse_redraw_params(&[
            group(
                "default_colors_set",
                vec![1.into(), 2.into(), 3.into(), 0.into(), 0.into()],
            ),
            group(
                "hl_attr_define",
                vec![
                    4.into(),
                    Value::Map(vec![
                        ("foreground".into(), 5.into()),
                        ("underdouble".into(), true.into()),
                        ("blend".into(), 6.into()),
                    ]),
                ],
            ),
            group("hl_group_set", vec!["Normal".into(), 4.into()]),
            group(
                "mode_info_set",
                vec![
                    true.into(),
                    Value::Array(vec![Value::Map(vec![(
                        "cursor_shape".into(),
                        "block".into(),
                    )])]),
                ],
            ),
            group("mode_change", vec!["normal".into(), 0.into()]),
            group("option_set", vec!["guifont".into(), "Mono".into()]),
            group(
                "popupmenu_show",
                vec![
                    Value::Array(vec![Value::Array(vec![
                        "word".into(),
                        "k".into(),
                        "m".into(),
                        "i".into(),
                    ])]),
                    (-1).into(),
                    2.into(),
                    3.into(),
                    4.into(),
                ],
            ),
            group("popupmenu_select", vec![0.into()]),
            group("popupmenu_hide", vec![]),
            group(
                "grid_scroll",
                vec![
                    1.into(),
                    0.into(),
                    5.into(),
                    1.into(),
                    6.into(),
                    (-2).into(),
                    1.into(),
                ],
            ),
            group("grid_cursor_goto", vec![1.into(), 2.into(), 3.into()]),
            group("grid_clear", vec![1.into()]),
            group("win_hide", vec![2.into()]),
            group("win_close", vec![2.into()]),
            group("grid_destroy", vec![2.into()]),
        ]);
        assert!(matches!(&events[..], [
            DefaultColorsSet {fg:1,bg:2,sp:3}, HlAttrDefine {id:4,attr:HlAttr{fg:Some(5),underdouble:true,blend:6,..}},
            HlGroupSet {hl_id:4,..}, ModeInfoSet {cursor_style_enabled:true,styles}, ModeChange {mode_idx:0,..}, OptionSet {..},
            PopupmenuShow {selected:-1,grid:4,items,..}, PopupmenuSelect{selected:0},PopupmenuHide,
            GridScroll {rows:-2,cols:1,..}, GridCursorGoto {row:2,col:3,..},GridClear{grid:1},WinHide{grid:2},WinClose{grid:2},GridDestroy{grid:2},
        ] if styles[0].cursor_shape=="block" && items[0].word=="word"));
    }
}
