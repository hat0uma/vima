#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn from_rgb_u32(rgb: u32) -> Self {
        Self {
            r: (rgb >> 16) as u8,
            g: (rgb >> 8) as u8,
            b: rgb as u8,
            a: 255,
        }
    }

    pub fn to_rgba_f32(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a].map(|channel| f32::from(channel) / 255.0)
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PointF {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PointI {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SizeF {
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SizeU {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl RectF {
    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let width = self.right().min(other.right()) - x;
        let height = self.bottom().min(other.bottom()) - y;
        (width > 0.0 && height > 0.0).then_some(Self {
            x,
            y,
            width,
            height,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RectI {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DpiScale {
    pub dpi: u32,
}

impl DpiScale {
    pub const DEFAULT: Self = Self::from_dpi(96);

    pub const fn from_dpi(dpi: u32) -> Self {
        Self { dpi }
    }

    pub fn scale_factor(&self) -> f32 {
        self.dpi as f32 / Self::DEFAULT.dpi as f32
    }
}

impl Default for DpiScale {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Font measurements expressed in physical pixels at the given DPI.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CellMetrics {
    pub cell_width: f32,
    pub line_height: f32,
    pub baseline: f32,
    pub underline_position: f32,
    pub underline_thickness: f32,
    pub dpi: DpiScale,
}

impl CellMetrics {
    pub fn snap_primary_metrics(self) -> Self {
        Self {
            cell_width: self.cell_width.round().max(1.0),
            line_height: self.line_height.round().max(1.0),
            ..self
        }
    }
}
