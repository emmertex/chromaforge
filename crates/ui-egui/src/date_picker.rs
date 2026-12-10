use crate::popup_typeahead::PopupItems;
use egui::{Response, RichText, Ui, vec2};

use crate::icons::Icon;
use crate::widgets::register;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Precision {
    Year,
    Month,
    Day,
}

impl Precision {
    pub const ALL: [Precision; 3] = [Precision::Year, Precision::Month, Precision::Day];

    fn id(self) -> &'static str {
        match self {
            Precision::Year => "year",
            Precision::Month => "month",
            Precision::Day => "day",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Precision::Year => "Year",
            Precision::Month => "Month",
            Precision::Day => "Day",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PickedDate {
    pub year: i32,
    pub month: Option<u8>,
    pub day: Option<u8>,
}

impl PickedDate {
    pub fn year(year: i32) -> Self {
        PickedDate { year, month: None, day: None }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let num = |a: usize, b: usize| s.get(a..b).filter(|t| t.bytes().all(|c| c.is_ascii_digit())).and_then(|t| t.parse::<u32>().ok());
        let year = i32::try_from(num(0, 4)?).ok()?;
        if s.len() == 4 {
            return Some(PickedDate::year(year));
        }
        let month = u8::try_from(num(5, 7)?).ok().filter(|m| (1..=12).contains(m))?;
        if s.get(4..5) != Some("-") {
            return None;
        }
        if s.len() == 7 {
            return Some(PickedDate { year, month: Some(month), day: None });
        }
        let day = u8::try_from(num(8, 10)?).ok().filter(|d| (1..=days_in_month(year, month)).contains(d))?;

        let time_ok = match s.len() {
            10 => true,
            13 | 16 | 19 => {
                matches!(s.get(10..11), Some("T" | " "))
                    && s.char_indices().skip(11).all(|(i, c)| if i == 13 || i == 16 { c == ':' } else { c.is_ascii_digit() })
            }
            _ => false,
        };
        (s.get(7..8) == Some("-") && time_ok).then_some(PickedDate { year, month: Some(month), day: Some(day) })
    }

    pub fn iso(&self) -> String {
        match (self.month, self.day) {
            (Some(m), Some(d)) => format!("{:04}-{m:02}-{d:02}", self.year),
            (Some(m), None) => format!("{:04}-{m:02}", self.year),
            _ => format!("{:04}", self.year),
        }
    }

    pub fn precision(&self) -> Precision {
        match (self.month, self.day) {
            (Some(_), Some(_)) => Precision::Day,
            (Some(_), None) => Precision::Month,
            _ => Precision::Year,
        }
    }

    pub fn first_day(&self) -> (i32, u8, u8) {
        (self.year, self.month.unwrap_or(1), self.day.unwrap_or(1))
    }

    pub fn last_day(&self) -> (i32, u8, u8) {
        let month = self.month.unwrap_or(12);
        (self.year, month, self.day.unwrap_or_else(|| days_in_month(self.year, month)))
    }
}

pub fn days_in_month(year: i32, month: u8) -> u8 {
    u8::try_from(lcc_catalog::dates::days_in_month(year, u32::from(month))).unwrap_or(0)
}

pub fn month_grid(year: i32, month: u8) -> Vec<Option<u8>> {
    use lcc_catalog::dates::{WEEKDAYS, weekday};
    let first = format!("{year:04}-{month:02}-01");
    let lead = weekday(&first).and_then(|w| WEEKDAYS.iter().position(|d| *d == w)).unwrap_or(0);
    let mut cells: Vec<Option<u8>> = std::iter::repeat_n(None, lead).chain((1..=days_in_month(year, month)).map(Some)).collect();
    while !cells.len().is_multiple_of(7) {
        cells.push(None);
    }
    cells
}

pub fn in_bounds(date: &PickedDate, min: Option<&PickedDate>, max: Option<&PickedDate>) -> bool {
    min.is_none_or(|m| date.last_day() >= m.first_day()) && max.is_none_or(|m| date.first_day() <= m.last_day())
}

pub const WEEKDAY_SHORT: [&str; 7] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];

#[derive(Clone, Copy, Debug)]
struct View {
    precision: Precision,
    year: i32,
    month: u8,
}

impl View {

    fn open(at: PickedDate, precision: Precision) -> View {
        View { precision, year: at.year.clamp(0, 9999), month: at.month.unwrap_or(1).clamp(1, 12) }
    }
}

fn step(v: View, forward: bool) -> View {
    let (year, month) = match v.precision {
        Precision::Day => {
            let m = i32::from(v.month) - 1 + if forward { 1 } else { -1 };
            (v.year.saturating_add(m.div_euclid(12)), u8::try_from(m.rem_euclid(12) + 1).unwrap_or(1))
        }
        Precision::Month => (v.year.saturating_add(if forward { 1 } else { -1 }), v.month),
        Precision::Year => {

            let page = v.year.div_euclid(12).saturating_add(if forward { 1 } else { -1 });
            (page.saturating_mul(12), v.month)
        }
    };
    let years = 0..=9999;
    let fits = match v.precision {
        Precision::Year => years.contains(&year) || years.contains(&year.saturating_add(11)),
        _ => years.contains(&year),
    };
    if fits { View { year, month, ..v } } else { v }
}

fn holds_today(cell: &PickedDate, today: Option<PickedDate>) -> bool {
    today.is_some_and(|t| t.first_day() >= cell.first_day() && t.first_day() <= cell.last_day())
}

pub struct DatePicker<'a> {
    id: String,
    value: &'a mut Option<PickedDate>,
    precisions: &'a [Precision],
    min: Option<PickedDate>,
    max: Option<PickedDate>,
    today: Option<PickedDate>,
}

impl<'a> DatePicker<'a> {

    pub fn new(id: impl Into<String>, value: &'a mut Option<PickedDate>) -> Self {
        DatePicker { id: id.into(), value, precisions: &Precision::ALL, min: None, max: None, today: None }
    }

    pub fn precisions(mut self, precisions: &'a [Precision]) -> Self {
        if !precisions.is_empty() {
            self.precisions = precisions;
        }
        self
    }

    pub fn min(mut self, min: Option<PickedDate>) -> Self {
        self.min = min;
        self
    }

    pub fn max(mut self, max: Option<PickedDate>) -> Self {
        self.max = max;
        self
    }

    pub fn today(mut self, today: Option<PickedDate>) -> Self {
        self.today = today;
        self
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        let DatePicker { id, value, precisions, min, max, today } = self;
        let mut button = crate::widgets::icon_button(ui, &format!("datePicker:{id}"), Icon::Calendar, vec2(24.0, 22.0), false, true, "Pick a date");
        register(ui.ctx(), format!("datePicker:{id}"), button.rect);
        let state = egui::Id::new(("datePicker", id.as_str()));
        if button.clicked() {

            let at = value.or(today).unwrap_or(PickedDate::year(2026));
            let fallback = if precisions.contains(&Precision::Day) { Precision::Day } else { precisions.first().copied().unwrap_or(Precision::Day) };
            let precision = value.map(|v| v.precision()).filter(|p| precisions.contains(p)).unwrap_or(fallback);
            ui.data_mut(|d| d.insert_temp(state, View::open(at, precision)));
        }
        let mut picked: Option<PickedDate> = None;
        let mut view = ui.data(|d| d.get_temp::<View>(state)).unwrap_or(View { precision: Precision::Day, year: 2026, month: 1 });
        egui::Popup::from_toggle_button_response(&button).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {

            ui.set_min_width(220.0);
            ui.set_max_width(240.0);

            crate::popup_typeahead::stays_open(ui);
            if precisions.len() > 1 {
                ui.horizontal(|ui| {
                    for p in precisions {
                        let r = ui.pick_label(view.precision == *p, crate::i18n::tr(p.label()));
                        register(ui.ctx(), format!("datePickerPrecision:{}:{id}", p.id()), r.rect);
                        if r.clicked() {
                            view.precision = *p;
                        }
                    }
                });
                ui.separator();
            }
            ui.horizontal(|ui| {
                let prev = crate::widgets::arrow_button(ui, "", Icon::ChevronLeft, true);
                prev.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), crate::i18n::tr("Previous page")));
                register(ui.ctx(), format!("datePickerPrev:{id}"), prev.rect);
                let title = match view.precision {
                    Precision::Day => crate::i18n::date_group_label(&format!("{:04}-{:02}", view.year, view.month), false),
                    Precision::Month => format!("{:04}", view.year),
                    Precision::Year => {
                        let first = view.year.div_euclid(12) * 12;
                        format!("{first:04}–{:04}", first + 11)
                    }
                };
                ui.label(RichText::new(title).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let next = crate::widgets::arrow_button(ui, "", Icon::ChevronRight, false);
                    next.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), crate::i18n::tr("Next page")));
                    register(ui.ctx(), format!("datePickerNext:{id}"), next.rect);
                    if next.clicked() {
                        view = step(view, true);
                    }
                    if prev.clicked() {
                        view = step(view, false);
                    }
                });
            });
            let cell = |ui: &mut Ui, date: PickedDate, text: String, picked: &mut Option<PickedDate>| {
                let allowed = in_bounds(&date, min.as_ref(), max.as_ref());
                let text = if holds_today(&date, today) { RichText::new(text).strong().underline() } else { RichText::new(text) };
                let r = ui.add_enabled(allowed, egui::Button::selectable(*value == Some(date), text).min_size(vec2(26.0, 0.0)));
                register(ui.ctx(), format!("datePickerCell:{}:{id}", date.iso()), r.rect);
                crate::popup_typeahead::register(ui, &r, *value == Some(date), false);
                if r.clicked() {
                    *picked = Some(date);
                }
            };
            egui::Grid::new(("datePickerGrid", id.as_str())).spacing(vec2(2.0, 2.0)).show(ui, |ui| match view.precision {
                Precision::Day => {
                    for name in WEEKDAY_SHORT {
                        ui.label(RichText::new(crate::i18n::tr(name)).weak());
                    }
                    ui.end_row();
                    for week in month_grid(view.year, view.month).chunks(7) {
                        for d in week {
                            match d {
                                Some(d) => {
                                    cell(ui, PickedDate { year: view.year, month: Some(view.month), day: Some(*d) }, d.to_string(), &mut picked)
                                }
                                None => {
                                    ui.label("");
                                }
                            }
                        }
                        ui.end_row();
                    }
                }
                Precision::Month => {
                    for row in 0..3u8 {
                        for col in 1..=4u8 {
                            let m = row * 4 + col;
                            let date = PickedDate { year: view.year, month: Some(m), day: None };
                            cell(ui, date, crate::i18n::date_group_label(&date.iso(), true), &mut picked);
                        }
                        ui.end_row();
                    }
                }
                Precision::Year => {
                    let first = view.year.div_euclid(12) * 12;
                    for row in 0..3 {
                        for col in 0..4 {
                            let y = first + row * 4 + col;
                            if (0..=9999).contains(&y) {
                                cell(ui, PickedDate::year(y), format!("{y:04}"), &mut picked);
                            }
                        }
                        ui.end_row();
                    }
                }
            });

            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                crate::widgets::take_escape(ui.ctx());
                ui.close();
            }
            if picked.is_some() {
                ui.close();
            }
        });
        ui.data_mut(|d| d.insert_temp(state, view));
        if let Some(date) = picked {
            *value = Some(date);
            button.mark_changed();
        }
        button
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_dates_read_and_write_iso() {
        let d = |s: &str| PickedDate::parse(s);
        assert_eq!(d("2026"), Some(PickedDate { year: 2026, month: None, day: None }));
        assert_eq!(d("2026-08"), Some(PickedDate { year: 2026, month: Some(8), day: None }));
        assert_eq!(d("2026-08-14"), Some(PickedDate { year: 2026, month: Some(8), day: Some(14) }));
        assert_eq!(d("2026-08-14T10:00").map(|p| p.iso()), Some("2026-08-14".to_string()), "a time is read past");
        for bad in ["", "26", "2026-13", "2026-02-30", "banana", "2026/08"] {
            assert_eq!(d(bad), None, "{bad}");
        }
        for s in ["2026", "2026-08", "2026-08-14", "0001-01-01", "9999-12-31"] {
            assert_eq!(d(s).map(|p| p.iso()).as_deref(), Some(s));
        }
        assert_eq!(d("2026-08").map(|p| p.precision()), Some(Precision::Month));

        assert_eq!(d("2026-02").map(|p| (p.first_day(), p.last_day())), Some(((2026, 2, 1), (2026, 2, 28))));
        assert_eq!(d("2028").map(|p| (p.first_day(), p.last_day())), Some(((2028, 1, 1), (2028, 12, 31))));
    }

    #[test]
    fn month_lengths_and_grids() {
        assert_eq!((days_in_month(2026, 2), days_in_month(2028, 2), days_in_month(1900, 2), days_in_month(2000, 2)), (28, 29, 28, 29));
        assert_eq!((days_in_month(2026, 4), days_in_month(2026, 12), days_in_month(2026, 13)), (30, 31, 0));

        let g = month_grid(2026, 8);
        assert_eq!(g.len() % 7, 0);
        assert_eq!(&g[..6], &[None, None, None, None, None, Some(1)]);
        assert_eq!(g.iter().flatten().count(), 31);
        assert_eq!(month_grid(2026, 6).first(), Some(&Some(1)), "June 2026 starts on a Monday");
    }

    #[test]
    fn paging_stops_at_the_ends() {
        let v = |precision, year, month| View { precision, year, month };
        let at = |v: View| (v.year, v.month);
        assert_eq!(at(step(v(Precision::Day, 2026, 12), true)), (2027, 1));
        assert_eq!(at(step(v(Precision::Day, 2026, 1), false)), (2025, 12));
        assert_eq!(at(step(v(Precision::Day, 0, 1), false)), (0, 1));
        assert_eq!(at(step(v(Precision::Day, 9999, 12), true)), (9999, 12));
        assert_eq!(at(step(v(Precision::Month, 0, 5), false)), (0, 5));
        assert_eq!(at(step(v(Precision::Month, 9999, 5), true)), (9999, 5));
        assert_eq!(at(step(v(Precision::Year, 5, 1), false)), (5, 1), "the first page of years");
        assert_eq!(at(step(v(Precision::Year, 9990, 1), true)), (9996, 1), "the page holding 9996–9999");
        assert_eq!(at(step(v(Precision::Year, 9996, 1), true)), (9996, 1), "the last page");
        assert_eq!(at(step(v(Precision::Year, 2026, 1), false)), (2004, 1), "the page 2004–2015");
        let huge = PickedDate { year: i32::MAX, month: Some(13), day: None };
        assert_eq!(at(View::open(huge, Precision::Day)), (9999, 12));
        assert_eq!(at(View::open(PickedDate { year: i32::MIN, month: Some(0), day: None }, Precision::Day)), (0, 1));
    }

    #[test]
    fn a_trailing_time_must_be_a_time() {
        for ok in ["2026-08-14T10", "2026-08-14T10:00", "2026-08-14 10:00:00"] {
            assert!(PickedDate::parse(ok).is_some(), "{ok}");
        }
        for bad in ["2026-08-14Tjunk", "2026-08-14T", "2026-08-14T1", "2026-08-14T10:0", "2026-08-14T10:00Z"] {
            assert_eq!(PickedDate::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn today_is_marked_at_every_precision() {
        let d = |s: &str| PickedDate::parse(s).unwrap();
        let today = Some(d("2026-10-09"));
        assert!(holds_today(&d("2026-10-09"), today) && holds_today(&d("2026-10"), today) && holds_today(&d("2026"), today));
        assert!(!holds_today(&d("2026-10-08"), today) && !holds_today(&d("2026-09"), today) && !holds_today(&d("2025"), today));
        assert!(!holds_today(&d("2026"), None));
    }

    #[test]
    fn bounds_keep_whole_values_in_range() {
        let d = |s: &str| PickedDate::parse(s).unwrap();
        let (min, max) = (Some(d("2026-03")), Some(d("2026-06-15")));
        let ok = |s: &str| in_bounds(&d(s), min.as_ref(), max.as_ref());
        assert!(ok("2026-03-01") && ok("2026-04") && ok("2026-06-15"));
        assert!(!ok("2026-02-28") && !ok("2026-06-16") && !ok("2026-07"));
        assert!(ok("2026-06"), "a month that reaches the bound counts");
        assert!(ok("2026") && !ok("2027") && !ok("2025"));
        assert!(in_bounds(&d("1999"), None, None));
    }
}
