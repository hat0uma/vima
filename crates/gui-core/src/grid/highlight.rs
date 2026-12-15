use gui_platform::Color;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DefaultColors {
    pub fg: u32,
    pub bg: u32,
    pub sp: u32,
}

impl Default for DefaultColors {
    fn default() -> Self {
        Self {
            fg: 0xffffff,
            bg: 0,
            sp: 0xff0000,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HlAttr {
    pub fg: Option<u32>,
    pub bg: Option<u32>,
    pub sp: Option<u32>,
    pub reverse: bool,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub undercurl: bool,
    pub underdouble: bool,
    pub underdotted: bool,
    pub underdashed: bool,
    pub strikethrough: bool,
    pub blend: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedColors {
    pub fg: Color,
    pub bg: Color,
    pub sp: Color,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub undercurl: bool,
    pub underdouble: bool,
    pub underdotted: bool,
    pub underdashed: bool,
    pub strikethrough: bool,
    pub blend: u8,
}

#[derive(Clone, Debug, Default)]
pub struct HlTable {
    pub defaults: DefaultColors,
    pub groups: HashMap<String, u64>,
    attrs: HashMap<u64, HlAttr>,
}

impl HlTable {
    pub fn define(&mut self, id: u64, attr: HlAttr) {
        self.attrs.insert(id, attr);
    }

    pub fn attr(&self, id: u64) -> HlAttr {
        self.attrs.get(&id).copied().unwrap_or_default()
    }

    pub fn resolve(&self, id: u64) -> ResolvedColors {
        let a = self.attr(id);
        let fg = Color::from_rgb_u32(a.fg.unwrap_or(self.defaults.fg));
        let bg = Color::from_rgb_u32(a.bg.unwrap_or(self.defaults.bg));
        ResolvedColors {
            fg: if a.reverse { bg } else { fg },
            bg: if a.reverse { fg } else { bg },
            sp: Color::from_rgb_u32(a.sp.unwrap_or(self.defaults.sp)),
            bold: a.bold,
            italic: a.italic,
            underline: a.underline,
            undercurl: a.undercurl,
            underdouble: a.underdouble,
            underdotted: a.underdotted,
            underdashed: a.underdashed,
            strikethrough: a.strikethrough,
            blend: a.blend,
        }
    }

    pub fn is_default_bg(&self, hl_id: u64) -> bool {
        let resolved = self.resolve(hl_id);
        resolved.bg == Color::from_rgb_u32(self.defaults.bg) && resolved.blend == 0
    }

    pub fn has_default_bg(&self, hl_id: u64) -> bool {
        self.is_default_bg(hl_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_applies_after_defaults() {
        let mut table = HlTable::default();
        assert!(table.is_default_bg(99));
        table.define(
            1,
            HlAttr {
                reverse: true,
                bg: Some(0xabcdef),
                bold: true,
                ..Default::default()
            },
        );
        let c = table.resolve(1);
        assert_eq!(c.fg, Color::from_rgb_u32(0xabcdef));
        assert_eq!(c.bg, Color::from_rgb_u32(0xffffff));
        assert!(c.bold);
        assert!(!table.is_default_bg(1));
        table.define(
            2,
            HlAttr {
                bg: Some(0),
                ..Default::default()
            },
        );
        assert!(table.has_default_bg(2));
    }
}
