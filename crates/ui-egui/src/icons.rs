//! Most are our own work. The arms that call `lucide!` stroke path data adapted from Lucide

use egui::epaint::{CubicBezierShape, QuadraticBezierShape};
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

macro_rules! icons {
    ($($(#[$doc:meta])* $name:ident,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon {
            $($(#[$doc])* $name,)*
        }

        impl Icon {

            pub const ALL: &[Icon] = &[$(Icon::$name),*];
        }
    };
}

icons! {
    Sidebar,
    SidebarTop,
    SidebarRight,
    Back,
    Forward,
    Search,
    Filter,
    Bell,
    Share,
    Help,
    Cloud,
    Sliders,
    Crop,
    Eraser,
    Mask,
    Eye,

    EyeOff,
    Presets,
    Versions,
    Activity,
    More,
    Tag,
    Info,
    GridPhoto,
    GridSquare,
    Single,
    Compare,
    Survey,
    Sort,
    Star,
    StarFilled,
    Circle,
    FlagPick,

    FlagPickFilled,
    FlagReject,

    FlagMarkPick,

    FlagMarkReject,

    FlagMarkNone,

    MaskOverlay,
    Gear,
    Filmstrip,
    BeforeAfter,
    ChevronDown,
    ChevronRight,
    ChevronLeft,
    ChevronUp,
    ChevronDoubleLeft,
    ChevronDoubleRight,
    Plus,
    Album,
    SmartAlbum,
    Stack,
    Folder,

    Pencil,
    Photos,
    Clock,
    Calendar,
    Trash,
    Curve,
    ProfileGrid,
    Close,
    Check,
    Brush,

    Menu,

    Dodge,

    Burn,

    PanelBottom,
    PopOut,
    Linear,
    Radial,
    PenPath,
    Lasso,
    Sky,
    Subject,
    Picker,

    RotateDrag,

    Target,
    /// The new look's pick-on-photo icon: a rectangle with a crosshair arm through the middle of each side and
    /// the point it picks. Every tool that works on a spot of the photo (not white balance: that keeps its
    /// eyedropper, [`Icon::Picker`]).
    PhotoTarget,
    /// A drive: a flat box with a light and a slot.
    Drive,
    /// A memory card: a card with a cut corner and two contacts.
    Card,
    /// A warning: a triangle with an exclamation mark.
    Warning,
    /// Three columns in a frame.
    Columns,
    /// A square frame: make the window or view as big as it can be.
    Maximize,
    /// Community chat : a speech bubble with three dots. Our own
    /// generic drawing, not any service's logo.
    Chat,

    FaceBox,
    /// Show clipping: a frame with its two top corners filled.
    Clipping,

    Printer,
    Book,
    Slideshow,
    Globe,

    /// Exported: a box with an arrow leaving it (unlike Share, which marks a published photo).
    Exported,

    MapPin,

    GradeAll,

    GradeShadows,

    GradeMidtones,

    GradeHighlights,

    Monitor,

    Sun,

    Moon,

    RedEye,

    Palette,

    Bucket,

    Object,

    Describe,

    Background,

    People,

    Landscape,

    Luminance,

    Depth,

    Link,

    Unlink,

    RotateLeft,

    RotateRight,

    FlipH,

    FlipV,

    SwapAspect,

    Reset,

    Straighten,

    GuidedUpright,

    Auto,

    MaskAdd,

    MaskSubtract,

    MaskIntersect,

    MaskInvert,

    Minus,

    Intersect,

    OverlayThirds,

    OverlayGrid,

    OverlayGolden,

    OverlayDiagonal,

    OverlayTriangle,

    OverlaySpiral,

    OverlayNone,

    Play,

    Pause,

    StepForward,

    StepBack,

    Bandage,

    Stamp,

    Sparkle,
}

fn flag_mark(pen: &Pen, color: Color32, solid: bool) {
    let pole = Stroke::new((1.9 * pen.k).max(1.2), color);
    pen.p.line_segment([pen.pt(4.5, 18.0), pen.pt(4.5, 2.2)], pole);
    let (a, b, n, c, d) = ((4.5, 2.5), (16.5, 2.5), (13.2, 6.4), (16.5, 10.3), (4.5, 10.3));
    if solid {
        for tri in [[a, b, n], [a, n, d], [d, n, c]] {
            let v: Vec<Pos2> = tri.iter().map(|&(x, y)| pen.pt(x, y)).collect();
            pen.p.add(Shape::convex_polygon(v, color, Stroke::NONE));
        }
    } else {
        pen.closed(&[a, b, n, c, d]);
    }
}

struct Pen<'a> {
    p: &'a Painter,
    r: Rect,
    s: Stroke,
    k: f32,

    turn: Option<(f32, f32)>,
}

impl Pen<'_> {
    fn pt(&self, x: f32, y: f32) -> Pos2 {
        let (x, y) = match self.turn {
            Some((c, s)) => (10.0 + (x - 10.0) * c - (y - 10.0) * s, 10.0 + (x - 10.0) * s + (y - 10.0) * c),
            None => (x, y),
        };
        pos2(self.r.min.x + x * self.k, self.r.min.y + y * self.k)
    }

    fn line(&self, pts: &[(f32, f32)]) {
        let v: Vec<Pos2> = pts.iter().map(|(x, y)| self.pt(*x, *y)).collect();
        if self.s.color.is_opaque() && self.s.width * self.p.pixels_per_point() >= 2.0 {
            for end in [v.first(), v.last()].into_iter().flatten() {
                self.p.circle_filled(*end, self.s.width / 2.0, self.s.color);
            }
        }
        self.p.add(Shape::line(v, self.s));
    }
    fn closed(&self, pts: &[(f32, f32)]) {
        let v: Vec<Pos2> = pts.iter().map(|(x, y)| self.pt(*x, *y)).collect();
        self.p.add(Shape::closed_line(v, self.s));
    }

    fn fill(&self, pts: &[(f32, f32)]) {
        let v: Vec<Pos2> = pts.iter().map(|(x, y)| self.pt(*x, *y)).collect();
        self.p.add(Shape::convex_polygon(v, self.s.color, Stroke::NONE));
    }

    fn half_disc(&self, cx: f32, cy: f32, r: f32, from_deg: f32) {
        let half: Vec<(f32, f32)> = (0..=16)
            .map(|i| {
                let a = (from_deg + 180.0 * i as f32 / 16.0).to_radians();
                (cx + r * a.cos(), cy + r * a.sin())
            })
            .collect();
        self.fill(&half);
    }
    fn circle(&self, x: f32, y: f32, r: f32) {
        self.p.circle_stroke(self.pt(x, y), r * self.k, self.s);
    }
    fn dot(&self, x: f32, y: f32, r: f32) {
        self.p.circle_filled(self.pt(x, y), r * self.k, self.s.color);
    }
    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32, round: f32) {
        self.p.rect_stroke(Rect::from_min_max(self.pt(x0, y0), self.pt(x1, y1)), round * self.k, self.s, egui::StrokeKind::Middle);
    }
    fn rect_fill(&self, x0: f32, y0: f32, x1: f32, y1: f32, round: f32) {
        self.p.rect_filled(Rect::from_min_max(self.pt(x0, y0), self.pt(x1, y1)), round * self.k, self.s.color);
    }

    fn subpaths(&self, subs: &[Sub]) {
        for sub in subs {
            match sub {
                Sub::Dot(x, y) => self.dot(*x, *y, self.s.width / 2.0 / self.k * 1.15),
                Sub::Open(pts) => self.line(pts),
                Sub::Closed(pts) => self.closed(pts),
            }
        }
    }

    fn fill_star_shaped(&self, centre: (f32, f32), pts: &[(f32, f32)]) {
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(self.pt(centre.0, centre.1), self.s.color);
        for (x, y) in pts {
            mesh.colored_vertex(self.pt(*x, *y), self.s.color);
        }
        let n = pts.len() as u32;
        for i in 0..n {
            mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
        }
        self.p.add(Shape::mesh(mesh));
        self.closed(pts);
    }

    fn dashed_circle(&self, cx: f32, cy: f32, r: f32, dashes: u32) {
        let step = 360.0 / dashes.max(1) as f32;
        for i in 0..dashes {
            let a = i as f32 * step - 90.0 + step / 4.0;
            self.arc(cx, cy, r, a, a + step / 2.0);
        }
    }
    fn arc(&self, cx: f32, cy: f32, r: f32, a0: f32, a1: f32) {
        let n = 24;
        let v: Vec<(f32, f32)> = (0..=n)
            .map(|i| {
                let a = (a0 + (a1 - a0) * i as f32 / n as f32).to_radians();
                (cx + r * a.cos(), cy + r * a.sin())
            })
            .collect();
        self.line(&v);
    }
}

fn star_pts(cx: f32, cy: f32, r: f32) -> Vec<(f32, f32)> {
    (0..10)
        .map(|i| {
            let a = (-90.0 + i as f32 * 36.0f32).to_radians();
            let rr = if i % 2 == 0 { r } else { r * 0.45 };
            (cx + rr * a.cos(), cy + rr * a.sin())
        })
        .collect()
}

/// The room the pick-on-photo target takes, its lines one point thick.
pub const PHOTO_TARGET: [f32; 2] = [15.0, 13.0];

/// A rectangle, a crosshair arm through the middle of each side, and the point it picks. All of it sits on
/// whole pixels, so it looks the same on every key and every screen.
fn photo_target(p: &Painter, centre: Pos2, color: Color32) {
    let [w, h] = PHOTO_TARGET;
    let px = p.pixels_per_point();
    let at = |v: f32| (v * px + 0.01).floor() / px;
    let (x0, y0) = (at(centre.x - w / 2.0), at(centre.y - h / 2.0));
    let block = |x: f32, y: f32, w: f32, h: f32| p.add(crate::look::paint::block(p, Rect::from_min_size(pos2(x0 + x, y0 + y), vec2(w, h)), color));
    let (mx, my) = ((w - 1.0) / 2.0, (h - 1.0) / 2.0);
    let (left, right, top, bottom) = (2.0, w - 3.0, 2.0, h - 3.0);
    // the frame, open where an arm crosses it so no pixel is drawn twice
    for y in [top, bottom] {
        block(left, y, mx - left, 1.0);
        block(mx + 1.0, y, right - mx, 1.0);
    }
    for x in [left, right] {
        block(x, top + 1.0, 1.0, my - top - 1.0);
        block(x, my + 1.0, 1.0, bottom - my - 1.0);
    }
    for y in [0.0, h - 5.0] {
        block(mx, y, 1.0, 5.0);
    }
    for x in [0.0, w - 5.0] {
        block(x, my, 5.0, 1.0);
    }
    block(mx, my, 1.0, 1.0);
}

/// Paint `icon` centred in `rect` (square area used) with `color`.
pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    paint_with(p, rect, icon, color, None);
}

pub fn paint_turned(p: &Painter, rect: Rect, icon: Icon, color: Color32, radians: f32) {
    paint_with(p, rect, icon, color, Some((radians.cos(), radians.sin())));
}

fn paint_with(p: &Painter, rect: Rect, icon: Icon, color: Color32, turn: Option<(f32, f32)>) {
    let side = rect.width().min(rect.height());

    let side = if matches!(
        icon,
        Icon::Back
            | Icon::Forward
            | Icon::ChevronDown
            | Icon::ChevronUp
            | Icon::ChevronLeft
            | Icon::ChevronRight
            | Icon::ChevronDoubleLeft
            | Icon::ChevronDoubleRight
    ) {
        side.min(16.0)
    } else {
        side
    };
    let r = Rect::from_center_size(rect.center(), vec2(side, side));
    let k = side / 20.0;
    let pen = Pen { p, r, s: Stroke::new((1.5 * k).max(1.0), color), k, turn };
    use Icon::*;
    match icon {
        Sidebar => {
            pen.rect(3.0, 4.0, 17.0, 16.0, 1.5);
            pen.line(&[(8.0, 4.0), (8.0, 16.0)]);
        }
        SidebarTop => {
            pen.rect(3.0, 4.0, 17.0, 16.0, 1.5);
            pen.line(&[(3.0, 8.5), (17.0, 8.5)]);
        }
        SidebarRight => {
            pen.rect(3.0, 4.0, 17.0, 16.0, 1.5);
            pen.line(&[(12.0, 4.0), (12.0, 16.0)]);
        }
        Monitor => {
            pen.rect(2.5, 3.5, 17.5, 13.5, 1.5);
            pen.line(&[(10.0, 13.5), (10.0, 16.5)]);
            pen.line(&[(6.5, 16.5), (13.5, 16.5)]);
        }
        Sun => {
            pen.circle(10.0, 10.0, 3.2);
            for i in 0..8 {
                let a = (i as f32 * 45.0).to_radians();
                let (c, s) = (a.cos(), a.sin());
                pen.line(&[(10.0 + 5.4 * c, 10.0 + 5.4 * s), (10.0 + 7.4 * c, 10.0 + 7.4 * s)]);
            }
        }
        Moon => {
            pen.arc(10.0, 10.0, 6.5, 2.9, 263.8);
            pen.arc(13.4, 6.4, 5.0, 214.9, 51.8);
        }
        Search => {
            pen.circle(8.5, 8.5, 5.0);
            pen.line(&[(12.2, 12.2), (16.5, 16.5)]);
        }
        Filter => pen.closed(&[(3.0, 4.0), (17.0, 4.0), (11.5, 10.5), (11.5, 16.0), (8.5, 14.5), (8.5, 10.5)]),
        Exported => {
            lucide!(pen, ["M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4", "m16 17 5-5-5-5", "M21 12H9"]);
        }
        Bell => {
            lucide!(pen, ["M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9", "M10.3 21a1.94 1.94 0 0 0 3.4 0"]);
        }
        Share => {
            pen.line(&[(6.0, 8.0), (4.0, 8.0), (4.0, 17.0), (16.0, 17.0), (16.0, 8.0), (14.0, 8.0)]);
            pen.line(&[(10.0, 12.0), (10.0, 2.5)]);
            pen.line(&[(6.5, 6.0), (10.0, 2.5), (13.5, 6.0)]);
        }
        Help => {
            pen.circle(10.0, 10.0, 7.5);
            pen.arc(10.0, 8.0, 2.5, 180.0, 400.0);
            pen.line(&[(10.0, 10.5), (10.0, 11.8)]);
            pen.dot(10.0, 14.2, 0.9);
        }
        Cloud => {
            lucide!(pen, ["M17.5 19H9a7 7 0 1 1 6.71-9h1.79a4.5 4.5 0 1 1 0 9Z"]);
        }
        Sliders => {
            lucide!(pen, ["M21 4h-7", "M10 4H3", "M21 12h-9", "M8 12H3", "M21 20h-5", "M12 20H3", "M14 2v4", "M8 10v4", "M16 18v4"]);
        }
        Crop => {
            lucide!(pen, ["M6 2v14a2 2 0 0 0 2 2h14", "M18 22V8a2 2 0 0 0-2-2H2"]);
        }
        Eraser => {
            lucide!(pen, ["m7 21-4.3-4.3c-1-1-1-2.5 0-3.4l9.6-9.6c1-1 2.5-1 3.4 0l5.6 5.6c1 1 1 2.5 0 3.4L13 21", "M22 21H7", "m5 11 9 9"]);
        }
        Mask => {
            pen.dashed_circle(10.0, 10.0, 7.5, 10);
            pen.dot(10.0, 10.0, 3.6);
        }
        Eye | RedEye => {
            lucide!(pen, ["M2.062 12.348a1 1 0 0 1 0-.696 10.75 10.75 0 0 1 19.876 0 1 1 0 0 1 0 .696 10.75 10.75 0 0 1-19.876 0"]);
            if icon == RedEye {
                pen.dot(10.0, 10.0, 3.0);
            } else {
                pen.circle(10.0, 10.0, 2.5);
            }
        }
        GradeAll => {
            pen.circle(10.0, 6.0, 3.2);
            pen.circle(5.5, 13.5, 3.2);
            pen.circle(14.5, 13.5, 3.2);
        }
        GradeShadows => {
            pen.circle(10.0, 10.0, 6.0);
            pen.dot(10.0, 10.0, 6.0);
        }
        GradeMidtones => {
            pen.circle(10.0, 10.0, 6.0);
            pen.half_disc(10.0, 10.0, 6.0, 90.0);
        }
        GradeHighlights => {
            pen.circle(10.0, 10.0, 4.0);
            for i in 0..8 {
                let a = (i as f32 * 45.0).to_radians();
                pen.line(&[(10.0 + 6.0 * a.cos(), 10.0 + 6.0 * a.sin()), (10.0 + 8.0 * a.cos(), 10.0 + 8.0 * a.sin())]);
            }
        }
        EyeOff => {
            lucide!(
                pen,
                [
                    "M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575 1 1 0 0 1 0 .696 10.747 10.747 0 0 1-1.444 2.49",
                    "M14.084 14.158a3 3 0 0 1-4.242-4.242",
                    "M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151 1 1 0 0 1 0-.696 10.75 10.75 0 0 1 4.446-5.143",
                    "m2 2 20 20",
                ]
            );
        }
        Presets => {
            lucide!(
                pen,
                [
                    "M11 17a4 4 0 0 1-8 0V5a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2Z",
                    "M16.7 13H19a2 2 0 0 1 2 2v4a2 2 0 0 1-2 2H7",
                    "M7 17h.01",
                    "m11 8 2.3-2.3a2.4 2.4 0 0 1 3.404.004L18.6 7.6a2.4 2.4 0 0 1 .026 3.434L9.9 19.8",
                ]
            );
        }
        Versions => {
            lucide!(pen, ["M7 2h10", "M5 6h14", "M5 10h14a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-8a2 2 0 0 1 2-2Z"]);
        }
        Activity => {
            lucide!(pen, ["M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8", "M3 3v5h5", "M12 7v5l4 2"]);
        }
        More => {
            for x in [5.0, 10.0, 15.0] {
                pen.dot(x, 10.0, 1.3);
            }
        }
        Tag => {
            pen.closed(&[(3.0, 3.5), (10.0, 3.5), (17.0, 10.5), (10.5, 17.0), (3.0, 10.0)]);
            pen.dot(7.0, 7.5, 1.2);
        }
        Info => {
            pen.circle(10.0, 10.0, 7.5);
            pen.line(&[(10.0, 9.0), (10.0, 14.0)]);
            pen.dot(10.0, 6.3, 0.9);
        }
        GridPhoto => {
            pen.rect_fill(3.0, 4.0, 10.0, 9.5, 0.5);
            pen.rect_fill(11.0, 4.0, 17.0, 9.5, 0.5);
            pen.rect_fill(3.0, 10.5, 8.0, 16.0, 0.5);
            pen.rect_fill(9.0, 10.5, 17.0, 16.0, 0.5);
        }
        GridSquare => {
            pen.rect_fill(3.5, 4.0, 9.5, 9.5, 0.5);
            pen.rect_fill(10.5, 4.0, 16.5, 9.5, 0.5);
            pen.rect_fill(3.5, 10.5, 9.5, 16.0, 0.5);
            pen.rect_fill(10.5, 10.5, 16.5, 16.0, 0.5);
        }
        Single => pen.rect_fill(3.0, 5.0, 17.0, 15.0, 0.5),
        Survey => {
            pen.rect(2.5, 3.5, 9.0, 9.0, 1.0);
            pen.rect(11.0, 3.5, 17.5, 9.0, 1.0);
            pen.rect(2.5, 11.0, 9.0, 16.5, 1.0);
            pen.rect(11.0, 11.0, 17.5, 16.5, 1.0);
        }
        Compare => {
            pen.rect_fill(2.0, 5.0, 8.8, 15.0, 0.5);
            pen.rect_fill(11.2, 5.0, 18.0, 15.0, 0.5);
        }
        Sort => {
            pen.line(&[(3.0, 5.0), (17.0, 5.0)]);
            pen.line(&[(3.0, 10.0), (13.0, 10.0)]);
            pen.line(&[(3.0, 15.0), (9.0, 15.0)]);
        }
        Star => pen.closed(&star_pts(10.0, 10.5, 7.5)),
        StarFilled => pen.fill_star_shaped((10.0, 10.5), &star_pts(10.0, 10.5, 7.5)),
        Circle => pen.circle(10.0, 10.0, 6.0),
        FlagPick => {
            lucide!(pen, ["M4 15s1-1 4-1 5 2 8 2 4-1 4-1V3s-1 1-4 1-5-2-8-2-4 1-4 1z", "M4 22v-7"]);
        }
        FlagPickFilled => {
            pen.line(&[(5.0, 17.0), (5.0, 3.5)]);

            pen.fill(&[(5.0, 3.5), (15.0, 3.5), (12.5, 7.0), (5.0, 7.5)]);
            pen.fill(&[(5.0, 6.5), (12.5, 7.0), (15.0, 10.5), (5.0, 10.5)]);
            pen.closed(&[(5.0, 3.5), (15.0, 3.5), (12.5, 7.0), (15.0, 10.5), (5.0, 10.5)]);
        }
        FlagReject => {
            lucide!(pen, ["M8 2c3 0 5 2 8 2s4-1 4-1v11", "M4 22V4", "M4 15s1-1 4-1 5 2 8 2", "m2 2 20 20"]);
        }
        MaskOverlay => {
            pen.closed(&[(2.5, 3.5), (17.5, 3.5), (17.5, 16.5), (2.5, 16.5)]);

            let blob: Vec<(f32, f32)> = (0..20)
                .map(|i| {
                    let a = (i as f32 / 20.0 * 360.0).to_radians();
                    (11.0 + 4.6 * a.cos(), 10.5 + 3.6 * a.sin())
                })
                .collect();
            let v: Vec<Pos2> = blob.iter().map(|&(x, y)| pen.pt(x, y)).collect();
            pen.p.add(Shape::convex_polygon(v, color.gamma_multiply(0.45), Stroke::NONE));
            pen.closed(&blob);
        }
        FlagMarkPick => flag_mark(&pen, color, true),
        FlagMarkNone => flag_mark(&pen, color, false),
        FlagMarkReject => {
            flag_mark(&pen, color, true);
            let bold = Stroke::new((2.1 * pen.k).max(1.3), color);
            pen.p.line_segment([pen.pt(10.8, 12.3), pen.pt(16.3, 17.8)], bold);
            pen.p.line_segment([pen.pt(16.3, 12.3), pen.pt(10.8, 17.8)], bold);
        }
        Gear => {
            lucide!(
                pen,
                [
                    "M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z",
                ]
            );
            pen.circle(10.0, 10.0, 2.5);
        }
        Filmstrip => {
            lucide!(
                pen,
                [
                    "M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2Z",
                    "M7 3v18",
                    "M3 7.5h4",
                    "M3 12h18",
                    "M3 16.5h4",
                    "M17 3v18",
                    "M17 7.5h4",
                    "M17 16.5h4",
                ]
            );
        }
        BeforeAfter => {
            pen.rect(3.0, 4.0, 17.0, 16.0, 1.0);
            pen.line(&[(10.0, 2.5), (10.0, 17.5)]);
            pen.rect_fill(10.0, 4.0, 17.0, 16.0, 0.5);
        }
        ChevronDown => pen.line(&[(5.0, 7.5), (10.0, 12.5), (15.0, 7.5)]),
        Forward | ChevronRight => pen.line(&[(7.5, 5.0), (12.5, 10.0), (7.5, 15.0)]),
        Back | ChevronLeft => pen.line(&[(12.5, 5.0), (7.5, 10.0), (12.5, 15.0)]),
        ChevronDoubleLeft => {
            pen.line(&[(9.0, 5.0), (4.0, 10.0), (9.0, 15.0)]);
            pen.line(&[(16.0, 5.0), (11.0, 10.0), (16.0, 15.0)]);
        }
        ChevronDoubleRight => {
            pen.line(&[(4.0, 5.0), (9.0, 10.0), (4.0, 15.0)]);
            pen.line(&[(11.0, 5.0), (16.0, 10.0), (11.0, 15.0)]);
        }
        ChevronUp => pen.line(&[(5.0, 12.5), (10.0, 7.5), (15.0, 12.5)]),
        Plus => {
            pen.line(&[(10.0, 4.0), (10.0, 16.0)]);
            pen.line(&[(4.0, 10.0), (16.0, 10.0)]);
        }
        Album => {
            pen.rect(3.0, 5.0, 15.0, 17.0, 1.0);
            pen.line(&[(6.0, 2.5), (17.5, 2.5), (17.5, 14.0)]);
        }
        Stack => {
            pen.rect(2.5, 7.0, 13.5, 17.5, 1.0);
            pen.line(&[(5.0, 4.5), (16.0, 4.5), (16.0, 14.5)]);
            pen.line(&[(7.5, 2.0), (18.5, 2.0), (18.5, 11.5)]);
        }
        SmartAlbum => {
            pen.rect(3.0, 5.0, 15.0, 17.0, 1.0);
            pen.line(&[(6.0, 2.5), (17.5, 2.5), (17.5, 14.0)]);

            pen.closed(&[(5.5, 8.5), (12.5, 8.5), (10.0, 11.5), (10.0, 14.5), (8.0, 13.5), (8.0, 11.5)]);
        }
        Folder => pen.closed(&[(2.5, 5.0), (8.0, 5.0), (9.5, 7.0), (17.5, 7.0), (17.5, 15.5), (2.5, 15.5)]),
        Pencil => {
            pen.closed(&[(4.0, 16.0), (4.5, 12.5), (13.5, 3.5), (16.5, 6.5), (7.5, 15.5)]);
            pen.line(&[(11.5, 5.5), (14.5, 8.5)]);
        }
        Photos => {
            pen.rect(2.5, 4.0, 17.5, 16.0, 1.5);
            pen.line(&[(2.5, 13.5), (7.0, 9.5), (11.0, 13.0), (13.5, 11.0), (17.5, 14.5)]);
            pen.dot(13.5, 7.5, 1.3);
        }
        Clock => {
            pen.circle(10.0, 10.0, 7.0);
            pen.line(&[(10.0, 5.5), (10.0, 10.0), (13.5, 11.5)]);
        }
        Calendar => {
            pen.rect(3.0, 4.5, 17.0, 17.0, 1.5);
            pen.line(&[(3.0, 8.5), (17.0, 8.5)]);
            pen.line(&[(7.0, 2.5), (7.0, 6.0)]);
            pen.line(&[(13.0, 2.5), (13.0, 6.0)]);
            pen.rect(11.0, 11.5, 14.0, 14.5, 0.5);
        }
        Trash => {
            pen.line(&[(3.0, 5.5), (17.0, 5.5)]);
            pen.line(&[(8.0, 5.5), (8.0, 3.0), (12.0, 3.0), (12.0, 5.5)]);
            pen.closed(&[(5.0, 5.5), (15.0, 5.5), (14.0, 17.0), (6.0, 17.0)]);
        }
        Curve => {
            pen.rect(3.0, 3.0, 17.0, 17.0, 1.5);
            let pts: Vec<(f32, f32)> = (0..=12)
                .map(|i| {
                    let t = i as f32 / 12.0;
                    let y = t * t * (3.0 - 2.0 * t);
                    (4.5 + 11.0 * t, 15.5 - 11.0 * y)
                })
                .collect();
            pen.line(&pts);
        }
        ProfileGrid => {
            pen.rect_fill(3.5, 3.5, 9.0, 9.0, 0.5);
            pen.rect_fill(11.0, 3.5, 16.5, 9.0, 0.5);
            pen.rect_fill(3.5, 11.0, 9.0, 16.5, 0.5);
            pen.circle(14.0, 14.0, 2.5);
            pen.line(&[(15.8, 15.8), (17.5, 17.5)]);
        }
        Close => {
            pen.line(&[(5.0, 5.0), (15.0, 15.0)]);
            pen.line(&[(15.0, 5.0), (5.0, 15.0)]);
        }
        Check => pen.line(&[(4.0, 10.5), (8.5, 15.0), (16.0, 5.5)]),
        Brush => {
            lucide!(
                pen,
                [
                    "m9.06 11.9 8.07-8.06a2.85 2.85 0 1 1 4.03 4.03l-8.06 8.08",
                    "M7.07 14.94c-1.66 0-3 1.35-3 3.02 0 1.33-2.5 1.52-2 2.02 1.08 1.1 2.49 2.02 4 2.02 2.2 0 4-1.8 4-4.04a3.01 3.01 0 0 0-3-3.02z",
                ]
            );
        }
        Menu => {
            for y in [5.0, 10.0, 15.0] {
                pen.line(&[(3.5, y), (16.5, y)]);
            }
        }
        Dodge => {
            pen.circle(10.0, 6.5, 4.5);
            pen.line(&[(10.0, 11.0), (10.0, 18.0)]);
        }
        Burn => {
            lucide!(
                pen,
                [
                    "M8.5 14.5A2.5 2.5 0 0 0 11 12c0-1.38-.5-2-1-3-1.072-2.143-.224-4.054 2-6 .5 2.5 2 4.9 4 6.5 2 1.6 3 3.5 3 5.5a7 7 0 1 1-14 0c0-1.153.433-2.294 1-3a2.5 2.5 0 0 0 2.5 2.5z"
                ]
            );
        }
        PanelBottom => {
            pen.rect(3.0, 4.0, 17.0, 16.0, 1.5);
            pen.line(&[(3.0, 12.0), (17.0, 12.0)]);
        }
        PopOut => {
            // a window with a smaller one lifted out over its corner: a panel floated free
            pen.rect(2.5, 3.5, 15.0, 13.5, 1.5);
            pen.rect_fill(10.0, 10.0, 17.5, 16.5, 1.0);
        }
        Linear => {
            pen.line(&[(2.5, 4.0), (17.5, 4.0)]);
            pen.line(&[(2.5, 16.0), (17.5, 16.0)]);
            for (x0, x1) in [(2.5, 4.5), (6.0, 7.2), (12.8, 14.0), (15.5, 17.5)] {
                pen.line(&[(x0, 10.0), (x1, 10.0)]);
            }
            pen.circle(10.0, 10.0, 1.6);
        }
        Radial => {
            pen.circle(10.0, 10.0, 7.5);
            pen.dashed_circle(10.0, 10.0, 4.3, 6);
            pen.dot(10.0, 10.0, 1.1);
        }
        // a path mask: an outline through square anchors, one pulled into a curve with its handle
        PenPath => {
            pen.closed(&[(3.5, 15.5), (6.0, 4.0), (16.5, 6.5), (14.5, 16.5)]);
            for (x, y) in [(3.5, 15.5), (6.0, 4.0), (16.5, 6.5), (14.5, 16.5)] {
                pen.rect(x - 1.4, y - 1.4, x + 1.4, y + 1.4, 0.0);
            }
            pen.line(&[(13.0, 3.5), (18.5, 9.5)]);
            pen.dot(13.0, 3.5, 1.0);
            pen.dot(18.5, 9.5, 1.0);
        }
        // a lasso: a loose loop with its tail
        Lasso => {
            pen.dashed_circle(10.5, 8.0, 6.5, 9);
            pen.line(&[(6.5, 13.0), (5.0, 16.0), (7.0, 18.5)]);
        }
        Sky => {
            lucide!(
                pen,
                [
                    "M12 2v2",
                    "m4.93 4.93 1.41 1.41",
                    "M20 12h2",
                    "m19.07 4.93-1.41 1.41",
                    "M15.947 12.65a4 4 0 0 0-5.925-4.128",
                    "M13 22H7a5 5 0 1 1 4.9-6H13a3 3 0 0 1 0 6Z",
                ]
            );
        }
        Subject => {
            pen.circle(10.0, 7.0, 3.0);
            pen.arc(10.0, 18.0, 6.5, 200.0, 340.0);
            pen.rect(2.5, 2.5, 17.5, 17.5, 2.0);
        }
        Printer => {
            pen.rect(6.0, 3.0, 14.0, 7.5, 0.5);
            pen.rect(3.0, 7.5, 17.0, 14.0, 1.5);
            pen.rect(6.0, 11.5, 14.0, 17.0, 0.5);
        }
        Book => {
            pen.closed(&[(10.0, 5.0), (3.0, 3.5), (3.0, 15.5), (10.0, 17.0), (17.0, 15.5), (17.0, 3.5)]);
            pen.line(&[(10.0, 5.0), (10.0, 17.0)]);
        }
        Slideshow => {
            pen.rect(2.5, 3.5, 17.5, 14.5, 1.5);
            pen.closed(&[(8.5, 6.5), (13.0, 9.0), (8.5, 11.5)]);
            pen.line(&[(7.0, 17.5), (13.0, 17.5)]);
        }
        MapPin => {
            lucide!(
                pen,
                [
                    "M20 10c0 4.993-5.539 10.193-7.399 11.799a1 1 0 0 1-1.202 0C9.539 20.193 4 14.993 4 10a8 8 0 0 1 16 0",
                    "M15 10a3 3 0 1 1-6 0a3 3 0 1 1 6 0"
                ]
            );
        }
        Globe => {
            pen.circle(10.0, 10.0, 7.0);
            pen.line(&[(3.0, 10.0), (17.0, 10.0)]);
            pen.p.add(Shape::ellipse_stroke(pen.pt(10.0, 10.0), vec2(3.0 * pen.k, 7.0 * pen.k), pen.s));
        }
        Clipping => {
            pen.rect(3.0, 3.0, 17.0, 17.0, 2.0);
            pen.fill(&[(3.0, 3.0), (9.0, 3.0), (3.0, 9.0)]);
            pen.fill(&[(11.0, 3.0), (17.0, 3.0), (17.0, 9.0)]);
        }
        FaceBox => {
            pen.line(&[(2.5, 7.0), (2.5, 2.5), (7.0, 2.5)]);
            pen.line(&[(13.0, 2.5), (17.5, 2.5), (17.5, 7.0)]);
            pen.line(&[(2.5, 13.0), (2.5, 17.5), (7.0, 17.5)]);
            pen.line(&[(13.0, 17.5), (17.5, 17.5), (17.5, 13.0)]);
            pen.circle(10.0, 8.5, 2.4);
            pen.arc(10.0, 16.0, 4.5, 215.0, 325.0);
        }
        Picker => {
            lucide!(
                pen,
                ["m2 22 1-1h3l9-9", "M3 21v-3l9-9", "m15 6 3.4-3.4a2.1 2.1 0 1 1 3 3L18 9l.4.4a2.1 2.1 0 1 1-3 3l-3.8-3.8a2.1 2.1 0 1 1 3-3l.4.4Z",]
            );
        }
        RotateDrag => {
            pen.arc(10.0, 14.0, 7.5, 200.0, 340.0);
            pen.line(&[(0.8, 9.6), (3.0, 11.9), (6.1, 11.0)]);
            pen.line(&[(19.2, 9.6), (17.0, 11.9), (13.9, 11.0)]);
        }
        PhotoTarget => photo_target(p, rect.center(), color),
        Drive => {
            pen.rect(2.5, 6.0, 17.5, 14.5, 1.5);
            pen.dot(14.2, 11.8, 1.2);
            pen.line(&[(5.5, 11.8), (9.5, 11.8)]);
        }
        Card => {
            pen.closed(&[(4.5, 2.5), (12.0, 2.5), (15.5, 6.0), (15.5, 17.5), (4.5, 17.5)]);
            pen.line(&[(7.3, 5.5), (7.3, 8.0)]);
            pen.line(&[(10.2, 5.5), (10.2, 8.0)]);
        }
        Warning => {
            pen.closed(&[(10.0, 3.0), (18.0, 17.0), (2.0, 17.0)]);
            pen.line(&[(10.0, 8.0), (10.0, 12.0)]);
            pen.dot(10.0, 14.3, 1.0);
        }
        Columns => {
            pen.rect(3.0, 4.0, 17.0, 16.0, 1.0);
            pen.line(&[(7.7, 4.0), (7.7, 16.0)]);
            pen.line(&[(12.3, 4.0), (12.3, 16.0)]);
        }
        Maximize => pen.rect(4.5, 4.5, 15.5, 15.5, 0.5),
        Target => {
            pen.circle(10.0, 10.0, 6.0);
            pen.line(&[(10.0, 1.5), (10.0, 6.0)]);
            pen.line(&[(10.0, 14.0), (10.0, 18.5)]);
            pen.line(&[(1.5, 10.0), (6.0, 10.0)]);
            pen.line(&[(14.0, 10.0), (18.5, 10.0)]);
            pen.dot(10.0, 10.0, 1.3);
        }
        Bucket => {
            pen.closed(&[(2.5, 9.0), (9.0, 2.5), (15.5, 9.0), (9.0, 15.5)]);
            pen.fill(&[(4.0, 10.5), (14.0, 10.5), (9.0, 15.5)]);
            pen.arc(9.0, 9.0, 4.0, 200.0, 340.0);
            pen.line(&[(15.5, 9.0), (17.0, 12.0)]);
            pen.dot(17.0, 15.0, 1.6);
        }
        Chat => {
            pen.closed(&[
                (4.5, 3.5),
                (15.5, 3.5),
                (17.0, 5.0),
                (17.0, 12.0),
                (15.5, 13.5),
                (9.0, 13.5),
                (5.5, 16.8),
                (5.5, 13.5),
                (4.5, 13.5),
                (3.0, 12.0),
                (3.0, 5.0),
            ]);
            for x in [6.8, 10.0, 13.2] {
                pen.dot(x, 8.5, 1.1);
            }
        }
        Object => {
            lucide!(
                pen,
                [
                    "M12.034 12.681a.498.498 0 0 1 .647-.647l9 3.5a.5.5 0 0 1-.033.943l-3.444 1.068a1 1 0 0 0-.66.66l-1.067 3.443a.5.5 0 0 1-.943.033z",
                    "M5 3a2 2 0 0 0-2 2",
                    "M19 3a2 2 0 0 1 2 2",
                    "M5 21a2 2 0 0 1-2-2",
                    "M9 3h1",
                    "M9 21h2",
                    "M14 3h1",
                    "M3 9v1",
                    "M21 9v2",
                    "M3 14v1",
                ]
            );
        }
        Describe => {
            lucide!(pen, ["M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z", "M13 8H7", "M17 12H7"]);
        }
        Background => {
            pen.rect(2.5, 2.5, 17.5, 17.5, 2.0);
            pen.line(&[(2.5, 11.5), (5.5, 8.0), (7.3, 10.0)]);
            pen.line(&[(12.7, 10.0), (14.5, 8.0), (17.5, 11.5)]);
            pen.circle(10.0, 9.0, 2.3);
            pen.arc(10.0, 17.5, 4.8, 200.0, 340.0);
        }
        People => {
            lucide!(
                pen,
                [
                    "M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2",
                    "M5 7a4 4 0 1 0 8 0a4 4 0 1 0 -8 0Z",
                    "M22 21v-2a4 4 0 0 0-3-3.87",
                    "M16 3.13a4 4 0 0 1 0 7.75",
                ]
            );
        }
        Landscape => {
            lucide!(pen, ["m8 3 4 8 5-5 5 15H2L8 3z", "M4.14 15.08c2.62-1.57 5.24-1.43 7.86.42 2.74 1.94 5.49 2 8.23.19"]);
        }
        Luminance => {
            pen.circle(10.0, 10.0, 7.5);
            pen.half_disc(10.0, 10.0, 5.0, -90.0);
        }
        Depth => {
            lucide!(
                pen,
                [
                    "m12.83 2.18a2 2 0 0 0-1.66 0L2.6 6.08a1 1 0 0 0 0 1.83l8.58 3.91a2 2 0 0 0 1.66 0l8.58-3.9a1 1 0 0 0 0-1.83Z",
                    "m22 17.65-9.17 4.16a2 2 0 0 1-1.66 0L2 17.65",
                    "m22 12.65-9.17 4.16a2 2 0 0 1-1.66 0L2 12.65",
                ]
            );
        }
        Palette => {
            lucide!(
                pen,
                [
                    "M12 2C6.5 2 2 6.5 2 12s4.5 10 10 10c.926 0 1.648-.746 1.648-1.688 0-.437-.18-.835-.437-1.125-.29-.289-.438-.652-.438-1.125a1.64 1.64 0 0 1 1.668-1.668h1.996c3.051 0 5.555-2.503 5.555-5.554C21.965 6.012 17.461 2 12 2z",
                    "M13.5 6.5h.01",
                    "M17.5 10.5h.01",
                    "M8.5 7.5h.01",
                    "M6.5 12.5h.01",
                ]
            );
        }
        Link => {
            lucide!(pen, ["M9 17H7A5 5 0 0 1 7 7h2", "M15 7h2a5 5 0 1 1 0 10h-2", "M8 12h8"]);
        }
        Unlink => {
            lucide!(pen, ["M9 17H7A5 5 0 0 1 7 7", "M15 7h2a5 5 0 0 1 4 8", "M8 12h4", "M2 2l20 20"]);
        }
        RotateLeft => {
            lucide!(pen, ["M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8", "M3 3v5h5"]);
        }
        RotateRight => {
            lucide!(pen, ["M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8", "M21 3v5h-5"]);
        }
        FlipH => {
            lucide!(pen, ["m3 7 5 5-5 5V7", "m21 7-5 5 5 5V7", "M12 20v2", "M12 14v2", "M12 8v2", "M12 2v2"]);
        }
        FlipV => {
            lucide!(pen, ["m17 3-5 5-5-5h10", "m17 21-5-5-5 5h10", "M4 12H2", "M10 12H8", "M16 12h-2", "M22 12h-2"]);
        }
        SwapAspect => {
            pen.rect(2.0, 10.0, 12.0, 17.0, 1.0);
            pen.rect(13.0, 5.0, 18.0, 17.0, 1.0);
            pen.arc(10.0, 8.0, 5.0, 180.0, 270.0);
            pen.line(&[(8.0, 1.5), (10.0, 3.0), (8.0, 4.5)]);
        }
        Reset => {
            lucide!(pen, ["M9 14 4 9l5-5", "M4 9h10.5a5.5 5.5 0 0 1 5.5 5.5a5.5 5.5 0 0 1-5.5 5.5H11"]);
        }
        GuidedUpright => {
            pen.rect(2.5, 3.0, 17.5, 17.0, 1.5);
            pen.line(&[(6.0, 15.0), (7.5, 5.0)]);
            pen.line(&[(14.0, 15.0), (12.5, 5.0)]);
            for (x, y) in [(6.0, 15.0), (7.5, 5.0), (14.0, 15.0), (12.5, 5.0)] {
                pen.dot(x, y, 1.4);
            }
        }
        Straighten => {
            lucide!(
                pen,
                [
                    "M21.3 15.3a2.4 2.4 0 0 1 0 3.4l-2.6 2.6a2.4 2.4 0 0 1-3.4 0L2.7 8.7a2.41 2.41 0 0 1 0-3.4l2.6-2.6a2.41 2.41 0 0 1 3.4 0Z",
                    "m14.5 12.5 2-2",
                    "m11.5 9.5 2-2",
                    "m8.5 6.5 2-2",
                    "m17.5 15.5 2-2",
                ]
            );
        }
        Auto => {
            lucide!(
                pen,
                [
                    "m21.64 3.64-1.28-1.28a1.21 1.21 0 0 0-1.72 0L2.36 18.64a1.21 1.21 0 0 0 0 1.72l1.28 1.28a1.2 1.2 0 0 0 1.72 0L21.64 5.36a1.2 1.2 0 0 0 0-1.72",
                    "m14 7 3 3",
                    "M5 6v4",
                    "M19 14v4",
                    "M10 2v2",
                    "M7 8H3",
                    "M21 16h-4",
                    "M11 3H9",
                ]
            );
        }
        MaskAdd => {
            lucide!(
                pen,
                [
                    "M4 16a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2v3a1 1 0 0 0 1 1h3a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H10a2 2 0 0 1-2-2v-3a1 1 0 0 0-1-1z"
                ]
            );
        }
        MaskSubtract => {
            lucide!(
                pen,
                [
                    "M10 22a2 2 0 0 1-2-2",
                    "M16 22h-2",
                    "M16 4a2 2 0 0 0-2-2H4a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h3a1 1 0 0 0 1-1v-5a2 2 0 0 1 2-2h5a1 1 0 0 0 1-1z",
                    "M20 8a2 2 0 0 1 2 2",
                    "M22 14v2",
                    "M22 20a2 2 0 0 1-2 2",
                ]
            );
        }
        MaskIntersect => {
            lucide!(
                pen,
                [
                    "M10 22a2 2 0 0 1-2-2",
                    "M14 2a2 2 0 0 1 2 2",
                    "M16 22h-2",
                    "M2 10V8",
                    "M2 4a2 2 0 0 1 2-2",
                    "M20 8a2 2 0 0 1 2 2",
                    "M22 14v2",
                    "M22 20a2 2 0 0 1-2 2",
                    "M4 16a2 2 0 0 1-2-2",
                    "M8 10a2 2 0 0 1 2-2h5a1 1 0 0 1 1 1v5a2 2 0 0 1-2 2H9a1 1 0 0 1-1-1z",
                    "M8 2h2",
                ]
            );
        }
        MaskInvert => {
            pen.rect(3.0, 3.0, 17.0, 17.0, 2.0);
            pen.fill(&[(10.0, 3.0), (17.0, 3.0), (17.0, 17.0), (10.0, 17.0)]);
        }
        Minus => {
            pen.line(&[(4.0, 10.0), (16.0, 10.0)]);
        }
        Intersect => {
            let mut pts = vec![(5.0, 16.0)];
            pts.extend((0..=12).map(|i| {
                let a = (180.0 + 180.0 * i as f32 / 12.0_f32).to_radians();
                (10.0 + 5.0 * a.cos(), 10.0 + 5.0 * a.sin())
            }));
            pts.push((15.0, 16.0));
            pen.line(&pts);
        }
        Play => {
            lucide!(pen, ["M6 3L20 12L6 21Z"]);
        }
        Pause => {
            lucide!(pen, ["M6 4h4v16H6Z", "M14 4h4v16h-4Z"]);
        }
        StepForward => {
            lucide!(pen, ["M5 4L15 12L5 20Z", "M19 5v14"]);
        }
        StepBack => {
            lucide!(pen, ["M19 20L9 12L19 4Z", "M5 19V5"]);
        }
        Bandage => {
            pen.line(&[(4.0, 12.0), (12.0, 4.0)]);
            pen.arc(14.0, 6.0, 2.83, 225.0, 405.0);
            pen.line(&[(16.0, 8.0), (8.0, 16.0)]);
            pen.arc(6.0, 14.0, 2.83, 45.0, 225.0);

            pen.line(&[(7.0, 9.0), (11.0, 13.0)]);
            pen.line(&[(9.0, 7.0), (13.0, 11.0)]);

            pen.dot(10.0, 10.0, 0.7);
        }
        Stamp => {
            pen.circle(10.0, 4.5, 2.2);

            pen.line(&[(9.2, 6.7), (9.2, 9.5), (5.5, 13.5)]);
            pen.line(&[(10.8, 6.7), (10.8, 9.5), (14.5, 13.5)]);

            pen.closed(&[(4.5, 13.5), (15.5, 13.5), (15.5, 15.5), (4.5, 15.5)]);

            pen.line(&[(3.0, 17.5), (17.0, 17.5)]);
        }
        Sparkle => {
            pen.closed(&[(10.0, 2.5), (11.5, 8.5), (17.5, 10.0), (11.5, 11.5), (10.0, 17.5), (8.5, 11.5), (2.5, 10.0), (8.5, 8.5)]);
            pen.closed(&[(15.5, 3.0), (16.0, 4.5), (17.5, 5.0), (16.0, 5.5), (15.5, 7.0), (15.0, 5.5), (13.5, 5.0), (15.0, 4.5)]);
        }
        OverlayThirds | OverlayGrid | OverlayGolden | OverlayDiagonal | OverlayTriangle | OverlaySpiral | OverlayNone => {
            overlay_icon(&pen, icon);
        }
    }
}

fn overlay_icon(pen: &Pen, icon: Icon) {
    use crate::state::CropOverlay as O;
    let kind = match icon {
        Icon::OverlayThirds => O::Thirds,
        Icon::OverlayGrid => O::Grid,
        Icon::OverlayGolden => O::Golden,
        Icon::OverlayDiagonal => O::Diagonal,
        Icon::OverlayTriangle => O::Triangle,
        Icon::OverlaySpiral => O::Spiral,
        _ => O::None,
    };
    let (x0, y0, w, h) = (2.0, 4.5, 16.0, 11.0);
    pen.rect(x0, y0, x0 + w, y0 + h, 1.0);
    let thin = Pen { s: Stroke::new((pen.s.width * 0.7).max(1.0), pen.s.color), ..*pen };
    let guides = if kind == O::Grid {
        [0.25f32, 0.5, 0.75].iter().flat_map(|&f| [vec![(f, 0.0), (f, 1.0)], vec![(0.0, f), (1.0, f)]]).collect()
    } else {
        crate::panels::crop_overlay::paths(kind, 0, w, h)
    };
    for g in guides {
        let pts: Vec<(f32, f32)> = g.iter().map(|&(u, v)| (x0 + u * w, y0 + v * h)).collect();
        thin.line(&pts);
    }
}

macro_rules! lucide {
    ($pen:expr, [$($d:expr),* $(,)?]) => {{
        static PARSED: std::sync::OnceLock<Vec<Sub>> = std::sync::OnceLock::new();
        $pen.subpaths(PARSED.get_or_init(|| lucide_subpaths(&[$($d),*])))
    }};
}
use lucide;

enum Sub {
    Dot(f32, f32),
    Open(Vec<(f32, f32)>),
    Closed(Vec<(f32, f32)>),
}

fn lucide_subpaths(paths: &[&str]) -> Vec<Sub> {
    const K: f32 = 20.0 / 24.0;
    let mut out = Vec::new();
    for (pts, closed) in paths.iter().flat_map(|d| svg_subpaths(d)) {
        let mut pts: Vec<(f32, f32)> = pts.into_iter().map(|(x, y)| (x * K, y * K)).collect();
        let Some(&(x0, y0)) = pts.first() else { continue };
        if pts.iter().all(|&(x, y)| (x - x0).abs() < 0.2 && (y - y0).abs() < 0.2) {
            out.push(Sub::Dot(x0, y0));
        } else if closed {
            if pts.len() > 2 && pts.last().is_some_and(|&(x, y)| (x - x0).hypot(y - y0) < 1e-3) {
                pts.pop();
            }
            out.push(Sub::Closed(pts));
        } else {
            out.push(Sub::Open(pts));
        }
    }
    out
}

fn svg_subpaths(d: &str) -> Vec<(Vec<(f32, f32)>, bool)> {
    let mut r =
        PathReader { lex: Lex { b: d.as_bytes(), i: 0 }, out: Vec::new(), cur: Vec::new(), at: (0.0, 0.0), start: (0.0, 0.0), last_ctrl: None };
    let mut cmd = 0u8;
    loop {
        if let Some(c) = r.lex.cmd() {
            cmd = c;
        } else if cmd == 0 || cmd.eq_ignore_ascii_case(&b'z') || !r.lex.at_number() {
            break;
        }
        let fresh = r.cur.is_empty();
        match r.step(cmd) {
            Some(next) => cmd = next,
            None => {
                if fresh {
                    r.cur.clear();
                }
                break;
            }
        }
    }
    if !r.cur.is_empty() {
        r.out.push((r.cur, false));
    }
    r.out
}

struct PathReader<'a> {
    lex: Lex<'a>,
    out: Vec<(Vec<(f32, f32)>, bool)>,
    cur: Vec<(f32, f32)>,

    at: (f32, f32),
    start: (f32, f32),

    last_ctrl: Option<(u8, (f32, f32))>,
}

impl PathReader<'_> {
    fn point(&mut self, rel: bool) -> Option<(f32, f32)> {
        let (ox, oy) = if rel { self.at } else { (0.0, 0.0) };
        Some((self.lex.num()? + ox, self.lex.num()? + oy))
    }

    fn reflected(&self, kind: u8) -> (f32, f32) {
        match self.last_ctrl {
            Some((k, (cx, cy))) if k == kind => (2.0 * self.at.0 - cx, 2.0 * self.at.1 - cy),
            _ => self.at,
        }
    }
    fn to(&mut self, p: (f32, f32)) {
        self.cur.push(p);
        self.at = p;
    }

    fn curve(&mut self, ctrl: &[(f32, f32)], end: (f32, f32)) {
        let p = |(x, y): (f32, f32)| pos2(x, y);

        let flat = match *ctrl {
            [c1, c2] => CubicBezierShape::from_points_stroke([p(self.at), p(c1), p(c2), p(end)], false, Color32::TRANSPARENT, Stroke::NONE)
                .flatten(Some(0.05)),
            [c] => {
                QuadraticBezierShape::from_points_stroke([p(self.at), p(c), p(end)], false, Color32::TRANSPARENT, Stroke::NONE).flatten(Some(0.05))
            }
            _ => Vec::new(),
        };
        self.cur.extend(flat.iter().skip(1).map(|q| (q.x, q.y)));
        self.to(end);
    }

    fn step(&mut self, cmd: u8) -> Option<u8> {
        let rel = cmd.is_ascii_lowercase();
        let upper = cmd.to_ascii_uppercase();

        if self.cur.is_empty() && upper != b'M' && upper != b'Z' {
            self.cur.push(self.at);
        }
        let mut ctrl = None;
        match upper {
            b'M' => {
                let p = self.point(rel)?;
                if !self.cur.is_empty() {
                    self.out.push((std::mem::take(&mut self.cur), false));
                }
                self.to(p);
                self.start = p;
                self.last_ctrl = None;
                return Some(if rel { b'l' } else { b'L' });
            }
            b'L' => {
                let p = self.point(rel)?;
                self.to(p);
            }
            b'H' => {
                let x = self.lex.num()? + if rel { self.at.0 } else { 0.0 };
                self.to((x, self.at.1));
            }
            b'V' => {
                let y = self.lex.num()? + if rel { self.at.1 } else { 0.0 };
                self.to((self.at.0, y));
            }
            b'C' | b'S' => {
                let c1 = if upper == b'C' { self.point(rel)? } else { self.reflected(b'C') };
                let (c2, end) = (self.point(rel)?, self.point(rel)?);
                self.curve(&[c1, c2], end);
                ctrl = Some((b'C', c2));
            }
            b'Q' | b'T' => {
                let c = if upper == b'Q' { self.point(rel)? } else { self.reflected(b'Q') };
                let end = self.point(rel)?;
                self.curve(&[c], end);
                ctrl = Some((b'Q', c));
            }
            b'A' => {
                let (rx, ry, rot) = (self.lex.num()?, self.lex.num()?, self.lex.num()?);
                let (large, sweep) = (self.lex.flag()?, self.lex.flag()?);
                let end = self.point(rel)?;
                arc_to(&mut self.cur, self.at, (rx, ry), rot, large, sweep, end);
                self.at = end;
            }
            b'Z' => {
                if !self.cur.is_empty() {
                    self.out.push((std::mem::take(&mut self.cur), true));
                }
                self.at = self.start;
            }
            _ => return None,
        }
        self.last_ctrl = ctrl;
        Some(cmd)
    }
}

struct Lex<'a> {
    b: &'a [u8],
    i: usize,
}

impl Lex<'_> {
    fn skip(&mut self) {
        while self.b.get(self.i).is_some_and(|c| c.is_ascii_whitespace() || *c == b',') {
            self.i += 1;
        }
    }
    fn cmd(&mut self) -> Option<u8> {
        self.skip();
        let c = *self.b.get(self.i)?;

        c.is_ascii_alphabetic().then(|| {
            self.i += 1;
            c
        })
    }
    fn at_number(&mut self) -> bool {
        self.skip();
        self.b.get(self.i).is_some_and(|c| c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.'))
    }
    fn num(&mut self) -> Option<f32> {
        self.skip();
        let start = self.i;
        if matches!(self.b.get(self.i), Some(b'-' | b'+')) {
            self.i += 1;
        }
        let (mut dot, mut exp) = (false, false);
        while let Some(c) = self.b.get(self.i) {
            match c {
                b'0'..=b'9' => {}

                b'.' if !dot && !exp => dot = true,
                b'e' | b'E' if self.i > start && !exp => {
                    exp = true;
                    self.i += 1;
                    if matches!(self.b.get(self.i), Some(b'-' | b'+')) {
                        self.i += 1;
                    }
                    continue;
                }
                _ => break,
            }
            self.i += 1;
        }
        std::str::from_utf8(self.b.get(start..self.i)?).ok()?.parse::<f32>().ok().filter(|v| v.is_finite())
    }

    fn flag(&mut self) -> Option<bool> {
        self.skip();
        let c = *self.b.get(self.i)?;
        self.i += 1;
        match c {
            b'0' => Some(false),
            b'1' => Some(true),
            _ => None,
        }
    }
}

fn arc_to(out: &mut Vec<(f32, f32)>, p0: (f32, f32), r: (f32, f32), rot_deg: f32, large: bool, sweep: bool, p1: (f32, f32)) {
    let (mut rx, mut ry) = (r.0.abs(), r.1.abs());
    if rx < 1e-6 || ry < 1e-6 || (p0.0 - p1.0).hypot(p0.1 - p1.1) < 1e-6 {
        out.push(p1);
        return;
    }
    let (s, c) = rot_deg.to_radians().sin_cos();
    let (dx, dy) = ((p0.0 - p1.0) / 2.0, (p0.1 - p1.1) / 2.0);
    let (x1, y1) = (c * dx + s * dy, -s * dx + c * dy);
    let lambda = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry);
    if lambda > 1.0 {
        rx *= lambda.sqrt();
        ry *= lambda.sqrt();
    }
    let num = rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1;
    let den = rx * rx * y1 * y1 + ry * ry * x1 * x1;
    let sign = if large == sweep { -1.0 } else { 1.0 };
    let coef = if den > 0.0 { (num / den).max(0.0).sqrt() * sign } else { 0.0 };
    let (cxp, cyp) = (coef * rx * y1 / ry, -coef * ry * x1 / rx);
    let (cx, cy) = (c * cxp - s * cyp + (p0.0 + p1.0) / 2.0, s * cxp + c * cyp + (p0.1 + p1.1) / 2.0);
    let angle = |ux: f32, uy: f32, vx: f32, vy: f32| (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    let (ux, uy) = ((x1 - cxp) / rx, (y1 - cyp) / ry);
    let (vx, vy) = ((-x1 - cxp) / rx, (-y1 - cyp) / ry);
    let t0 = angle(1.0, 0.0, ux, uy);
    let mut dt = angle(ux, uy, vx, vy);
    let tau = std::f32::consts::TAU;
    if !sweep && dt > 0.0 {
        dt -= tau;
    } else if sweep && dt < 0.0 {
        dt += tau;
    }
    let n = ((dt.abs() / (tau / 32.0)).ceil() as usize).clamp(2, 64);
    for i in 1..=n {
        let t = t0 + dt * i as f32 / n as f32;
        let (st, ct) = t.sin_cos();
        out.push((c * rx * ct - s * ry * st + cx, s * rx * ct + c * ry * st + cy));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_arrowheads_have_both_halves() {
        for icon in [Icon::Back, Icon::Forward] {
            for scale in [1.0, 2.0] {
                let mut view = crate::headless::HeadlessView::new();
                let raw = crate::headless::HeadlessView::raw_input(vec2(64.0, 64.0), scale, 0.0, vec![]);
                view.run(raw, |ui| {
                    ui.painter().rect_filled(ui.max_rect(), 0.0, Color32::BLACK);
                    paint(ui.painter(), Rect::from_center_size(pos2(32.0, 32.0), vec2(18.6, 18.6)), icon, Color32::WHITE);
                });
                let image = view.paint(&Default::default());
                let middle = image.pixels.len() / 2;
                let upper: u64 = image.pixels[..middle].iter().map(|p| u64::from(p.r())).sum();
                let lower: u64 = image.pixels[middle..].iter().map(|p| u64::from(p.r())).sum();
                assert!(upper > 0 && lower > 0, "the arrow must render");
                assert!(upper.abs_diff(lower) < upper / 20, "arrowhead must be symmetric at scale {scale}: {upper} above, {lower} below");
            }
        }
    }

    #[test]
    fn svg_path_reader_handles_arcs_packed_numbers_and_closes() {
        let subs = svg_subpaths("M9 12a3 3 0 1 0 6 0a3 3 0 1 0 -6 0Z");
        assert_eq!(subs.len(), 1);
        let (pts, closed) = &subs[0];
        assert!(*closed);
        assert!(pts.iter().all(|(x, y)| ((x - 12.0).hypot(y - 12.0) - 3.0).abs() < 0.01), "every point on the circle");

        let subs = svg_subpaths("m15 6 3.4-3.4l.4.4M7 17h.01");
        assert_eq!(subs.len(), 2);
        let (a, b) = (&subs[0].0, &subs[1].0);
        assert_eq!(a.len(), 3);
        assert!((a[1].0 - 18.4).abs() < 1e-4 && (a[1].1 - 2.6).abs() < 1e-4);
        assert!((a[2].0 - 18.8).abs() < 1e-4 && (a[2].1 - 3.0).abs() < 1e-4);
        assert!((b[1].0 - 7.01).abs() < 1e-4);

        let subs = svg_subpaths("M2 2h4v4zl1 1");
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[1].0[0], (2.0, 2.0));

        assert_eq!(svg_subpaths("M2 2h4v4zX").len(), 1);

        assert_eq!(svg_subpaths("M1e1.5L3 4")[0].0[0], (10.0, 0.5));

        let (pts, _) = &svg_subpaths("M0 0C0 10 10 10 10 0")[0];
        assert!(pts.len() > 4);
        assert_eq!(pts.last(), Some(&(10.0, 0.0)));
        assert!(pts.iter().any(|(_, y)| *y > 7.0), "bulges towards the control points");
    }

    #[test]
    fn svg_path_reader_never_panics_on_junk() {
        for d in [
            "",
            "Z",
            "M",
            "M1",
            "M1 2 L",
            "a",
            "A1 1 0 2 1 3 3",
            "M0 0A0 0 0 1 1 5 5",
            "M0 0a1e40 1 0 1 1 2 2",
            "M1e 2",
            "M0 0c1",
            "q",
            "M--1 2",
            "M0 0 L NaN 1",
            "✓M0 0",
        ] {
            let _ = svg_subpaths(d);
        }

        let mut seed = 0x2545_f491_u32;
        for _ in 0..2000 {
            let s: String = (0..24)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    *b"MmLlHhVvCcSsQqTtAaZz0123456789.-, e".get(seed as usize % 35).unwrap_or(&b' ') as char
                })
                .collect();
            for (pts, _) in svg_subpaths(&s) {
                assert!(pts.iter().all(|(x, y)| x.is_finite() && y.is_finite()), "{s:?} gave non-finite points");
            }
        }
    }

    #[test]
    fn every_icon_draws_something() {
        for &icon in Icon::ALL {
            let mut view = crate::headless::HeadlessView::new();
            let raw = crate::headless::HeadlessView::raw_input(vec2(32.0, 32.0), 1.0, 0.0, vec![]);
            view.run(raw, |ui| {
                ui.painter().rect_filled(ui.max_rect(), 0.0, Color32::BLACK);
                paint(ui.painter(), Rect::from_min_size(pos2(8.0, 8.0), vec2(16.0, 16.0)), icon, Color32::WHITE);
            });
            let image = view.paint(&Default::default());
            let lit = image.pixels.iter().filter(|p| p.r() > 60).count();
            assert!(lit > 6, "{icon:?} drew only {lit} pixels");
        }
    }

    #[test]
    #[ignore]
    fn icon_contact_sheet() {
        let Ok(path) = std::env::var("ICON_SHEET") else { return };
        let cols = 6;
        let (cw, ch) = (200.0, 76.0);
        let rows = Icon::ALL.len().div_ceil(cols);
        let size = vec2(cols as f32 * cw, rows as f32 * ch);
        let mut view = crate::headless::HeadlessView::new();
        let raw = crate::headless::HeadlessView::raw_input(size, 2.0, 0.0, vec![]);
        view.run(raw, |ui| {
            let p = ui.painter();
            p.rect_filled(ui.max_rect(), 0.0, Color32::from_gray(38));
            for (i, icon) in Icon::ALL.iter().enumerate() {
                let o = pos2((i % cols) as f32 * cw, (i / cols) as f32 * ch);
                paint(p, Rect::from_min_size(o + vec2(6.0, 6.0), vec2(48.0, 48.0)), *icon, Color32::from_gray(225));
                paint(p, Rect::from_min_size(o + vec2(62.0, 22.0), vec2(16.0, 16.0)), *icon, Color32::from_gray(200));
                p.text(o + vec2(6.0, 58.0), egui::Align2::LEFT_TOP, format!("{icon:?}"), egui::FontId::proportional(11.0), Color32::from_gray(160));
            }
        });
        let img = view.paint(&Default::default());
        let image = lcc_raster::Rgba8 { width: img.size[0], height: img.size[1], data: img.pixels.iter().map(|c| c.to_array()).collect() };
        let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&image), &lcc_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(path, png).unwrap();
    }
}
