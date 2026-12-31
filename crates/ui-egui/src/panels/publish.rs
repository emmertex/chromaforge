use crate::json_ext::JsonExt as _;
use crate::popup_typeahead::PopupItems;
use egui::{Align2, Sense, pos2, vec2};
use serde_json::{Value, json};

use crate::LccApp;
use crate::module::PanelId;
use crate::theme::Tokens;
use crate::widgets::register;

const TASK: &str = lcc_brand::msgid("Publish");

/// A publish service's own settings as the Publish Service dialog edits them (and, in the panel, the name of a
/// collection being made).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Form {
    editing: Option<String>,
    kind: String,
    name: String,
    dir: String,
    sftp_saved: String,
    sftp_host: String,
    sftp_port: String,
    sftp_user: String,
    sftp_path: String,
    sftp_key: String,
    immich_account: String,
    immich_send: String,
    delete_removed: bool,
    stack_tops_only: bool,
    plugin_settings: String,
    servers: Vec<String>,
    accounts: Vec<(String, String)>,
    plugins: Vec<(String, String)>,
    coll_for: Option<String>,
    coll_name: String,
    /// Why a publish run would refuse the service's stored export settings (the run's own refusal, [`lcc_engine::cmd::publish::read_stored_export`]),
    /// shown over the dialog: the dialog opens them anyway, so they can be saved again.
    stored_refusal: Option<String>,
}

fn form_id() -> egui::Id {
    egui::Id::new("publish-panel-form")
}

fn services(app: &mut LccApp, ui: &egui::Ui) -> Value {
    let id = egui::Id::new("publish-services-cache");
    let now = ui.ctx().input(|i| i.time);
    let rev = app.session.catalog.revision;
    if let Some((t, r, v)) = ui.data(|d| d.get_temp::<(f64, u64, Value)>(id))
        && r == rev
        && now - t < 2.0
    {
        return v;
    }
    let v = app.session.execute("publish.services", &json!({})).unwrap_or(Value::Null);
    ui.data_mut(|d| d.insert_temp(id, (now, rev, v.clone())));
    v
}

fn refresh(ui: &egui::Ui) {
    ui.data_mut(|d| d.remove::<(f64, u64, Value)>(egui::Id::new("publish-services-cache")));
}

pub fn show(app: &mut LccApp, ui: &mut egui::Ui, side: &[PanelId]) {
    let (r, open) = super::classic::header(app, ui, PanelId::Publish, side);
    let _ = r;
    if !open {
        return;
    }
    let dense = crate::look::dense(ui).is_some();
    let mut inner = |ui: &mut egui::Ui| {
        egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 12, top: if dense { 0 } else { 4 }, bottom: if dense { 0 } else { 8 } }).show(
            ui,
            |ui| {
                ui.spacing_mut().item_spacing.y = if dense { 0.0 } else { 4.0 };
                body(app, ui);
            },
        );
    };
    if dense {
        // the services on the kit's sunken tray
        crate::look::rows::card(ui, None, inner);
    } else {
        inner(ui);
    }
}

/// Side margin of the panel's body: the rows are drawn over it, to the edges.
const PAD: f32 = 12.0;

/// The size of the panel's notes: the body size (10.5) in the new look.
fn note_size(ui: &egui::Ui, classic: f32) -> f32 {
    crate::look::dense(ui).map_or(classic, |s| s.text.body)
}

fn body(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    // the Publish Service dialog (and its Republish Photos? question) may have changed a service: when it
    // closes, read the services again rather than show the cached list
    let dialog_open = matches!(app.ui.dialog, Some(crate::state::Dialog::PublishService { .. } | crate::state::Dialog::PublishRepublish { .. }));
    let open_id = egui::Id::new("publish-service-dialog-open");
    if ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false) && !dialog_open {
        refresh(ui);
    }
    ui.data_mut(|d| d.insert_temp(open_id, dialog_open));
    let v = services(app, ui);
    let mut form: Form = ui.data(|d| d.get_temp(form_id())).unwrap_or_default();
    let list = v.field("services").as_array().cloned().unwrap_or_default();
    if v.is_null() {
        ui.label(egui::RichText::new(crate::i18n::tr("Publish services need a catalog on disk.")).color(t.text_dim).size(note_size(ui, 11.5)));
        return;
    }
    if list.is_empty() {
        ui.label(egui::RichText::new(crate::i18n::tr("Publish collections to a folder kept in sync.")).color(t.text_dim).size(note_size(ui, 11.5)));
    }
    let shown = match app.session.source {
        lcc_engine::LibrarySource::Album(a) => Some(a.0),
        _ => None,
    };
    for svc in &list {
        let sid = svc["id"].as_str().unwrap_or_default().to_string();
        let name = svc["name"].as_str().unwrap_or_default();
        let kind = kind_label(svc["kind"].as_str().unwrap_or_default(), &form.plugins);
        let resp = if let Some(s) = crate::look::dense(ui) {
            // the kit's row, as wide as the panel; a long name is cut and the full one is on hover
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), s.grid.list_row), Sense::hover());
            let full = rect.expand2(vec2(PAD, 0.0));
            let resp = ui.interact(full, ui.id().with(("publish-service", &sid)), Sense::click());
            let title = format!("{name}  ·  {kind}");
            let row = crate::look::Row { name: &title, strong: true, ..Default::default() };
            let d = crate::look::Draw::of(ui);
            d.row(full, &row, crate::look::parts::state_of(&resp, crate::look::PLAIN));
            resp.on_hover_text(&title)
        } else {
            ui.add(egui::Label::new(egui::RichText::new(format!("{name}  ·  {kind}")).strong().size(12.0)).sense(Sense::click()))
        };
        register(ui.ctx(), format!("publishService:{sid}"), resp.rect);
        resp.context_menu(|ui| {
            if ui.button(crate::i18n::tr("Edit Settings…")).clicked() {
                // read the service again: the panel's list can be up to 2 s old, from before a Save
                if let Err(e) = open_dialog_for(app, &json!({"service": sid})) {
                    app.toast_error(ui.ctx(), e);
                }
                ui.close();
            }
            let row = ui.button(crate::i18n::tr("Create Published Collection…"));
            register(ui.ctx(), "button:publishNewCollection", row.rect);
            if row.clicked() {
                form.coll_for = Some(sid.clone());
                form.coll_name.clear();
                ui.close();
            }
            // the rule editor, as Create Smart Collection…; Create makes it a collection of this service
            let row = ui.button(crate::i18n::tr("Create Smart Published Collection…"));
            register(ui.ctx(), "button:publishNewSmartCollection", row.rect);
            if row.clicked() {
                let _ = app.run("dialog.smartAlbum", json!({"service": sid}));
                ui.close();
            }
            if ui.button(crate::i18n::tr("Publish All")).clicked() {
                for c in svc["collections"].as_array().into_iter().flatten() {
                    if let Some(a) = c["album"].as_u64() {
                        publish(app, ui.ctx(), a);
                    }
                }
                ui.close();
            }
            if ui.button(crate::i18n::tr("Delete Publish Service")).clicked() {
                if let Err(e) = app.run("publish.deleteService", json!({"service": sid})) {
                    app.toast_error(ui.ctx(), e);
                }
                refresh(ui);
                ui.close();
            }
        });
        // by name, as Lightroom Classic lists them (accents and case don't count first: "Óscar" with the O's)
        let mut colls: Vec<&Value> = svc["collections"].as_array().into_iter().flatten().collect();
        colls.sort_by(|a, b| lcc_catalog::names::name_order(a["name"].as_str().unwrap_or_default(), b["name"].as_str().unwrap_or_default()));
        for c in colls {
            let Some(album) = c["album"].as_u64() else { continue };
            let pending = ["new", "modified", "toRemove"].iter().filter_map(|k| c[*k].as_u64()).sum::<u64>();
            let cname = c["name"].as_str().unwrap_or_default();
            let smart = app.session.catalog.album(lcc_catalog::AlbumId(album)).is_some_and(|a| a.is_smart());
            let dense = crate::look::dense(ui);
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), dense.map_or(20.0, |s| s.grid.list_row)), Sense::click());
            register(ui.ctx(), format!("publishCollection:{album}"), rect);
            let selected = shown == Some(album);
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, cname));
            // the Collections panel's icons: a smart published collection is told from a plain one at a glance
            let icon = if smart { crate::icons::Icon::SmartAlbum } else { crate::icons::Icon::Album };
            let count = if pending > 0 { format!("{pending}") } else { c["published"].as_u64().unwrap_or(0).to_string() };
            let resp = if dense.is_some() {
                let full = rect.expand2(vec2(PAD, 0.0));
                let row = crate::look::Row { icon: Some(icon), name: cname, end: &count, ..Default::default() };
                crate::look::Draw::of(ui).row(full, &row, crate::look::parts::state_of(&resp, crate::look::Is { selected, enabled: true }));
                resp
            } else {
                if selected {
                    ui.painter().rect_filled(rect, 3.0, t.accent.gamma_multiply(0.35));
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, 3.0, t.hover);
                }
                let icon_rect = egui::Rect::from_min_size(pos2(rect.left() + 10.0, rect.center().y - 7.0), vec2(14.0, 14.0));
                crate::icons::paint(ui.painter(), icon_rect, icon, if selected { t.text } else { t.icon });
                register(ui.ctx(), format!("publishCollectionIcon:{album}:{}", if smart { "smart" } else { "plain" }), icon_rect);
                let col = if pending > 0 { t.accent } else { t.text_dim };
                let count_galley = ui.painter().layout_no_wrap(count.clone(), t.font(11.5), col);
                // the visible end of the row: when the sidebar is scrolled sideways (a deep folder tree widens it) the count
                // stays in view, as a Collections row's does
                let edge = rect.right().min(crate::panels::left::visible_right(ui));
                let count_rect = egui::Rect::from_min_size(
                    pos2(edge - 4.0 - count_galley.size().x, rect.center().y - count_galley.size().y / 2.0),
                    count_galley.size(),
                );
                // the name gives way to the count, as in the Collections panel: cut with an ellipsis, in full on hover
                let font = t.font(12.0);
                let name_left = rect.left() + 30.0;
                let room = (count_rect.left() - 8.0 - name_left).max(0.0);
                let measure = |s: &str| ui.painter().layout_no_wrap(s.to_string(), font.clone(), t.text).size().x;
                let shown = crate::widgets::elide_head(cname, room, measure);
                let name_rect = ui.painter().text(pos2(name_left, rect.center().y), Align2::LEFT_CENTER, &shown, font, t.text);
                register(ui.ctx(), format!("publishCollectionName:{album}"), name_rect);
                register(ui.ctx(), format!("publishCollectionCount:{album}"), count_rect);
                ui.painter().galley(count_rect.min, count_galley, col);
                if shown != cname { resp.on_hover_text(cname) } else { resp }
            };
            if resp.clicked() {
                let _ = app.run("library.source", json!({"kind": "album", "id": album}));
            }
            resp.context_menu(|ui| {
                if ui.button(crate::i18n::tr("Publish Now")).clicked() {
                    publish(app, ui.ctx(), album);
                    ui.close();
                }
                if smart && ui.button(crate::i18n::tr("Edit Smart Collection…")).clicked() {
                    let _ = app.run("dialog.smartAlbum", json!({"id": album}));
                    ui.close();
                }
                if ui.button(crate::i18n::tr("Mark as Up-to-Date")).clicked() {
                    let _ = app.run("publish.markUpToDate", json!({"collection": album}));
                    refresh(ui);
                    ui.close();
                }
                if ui.button(crate::i18n::tr("Delete Published Collection")).clicked() {
                    if let Err(e) = app.run("publish.deleteCollection", json!({"collection": album})) {
                        app.toast_error(ui.ctx(), e);
                    }
                    refresh(ui);
                    ui.close();
                }
            });
        }
        if form.coll_for.as_deref() == Some(sid.as_str()) {
            ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut form.coll_name).hint_text(crate::i18n::tr("Collection name")).desired_width(120.0));
                crate::access::label(&r, "Collection name");
                register(ui.ctx(), "publishCollectionName", r.rect);
                let go = ui.button(crate::i18n::tr("Create")).clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                if go {
                    match app
                        .run("publish.createCollection", json!({"service": sid, "name": form.coll_name.trim(), "addSelected": true, "show": true}))
                    {
                        Ok(_) => form.coll_for = None,
                        Err(e) => app.toast_error(ui.ctx(), e),
                    }
                    refresh(ui);
                }
                if ui.button(crate::i18n::tr("Cancel")).clicked() {
                    form.coll_for = None;
                }
            });
        }
    }
    if let Some(a) = shown.filter(|a| list.iter().any(|s| s["collections"].as_array().into_iter().flatten().any(|c| c["album"].as_u64() == Some(*a))))
    {
        status_line(app, ui, a);
    }
    ui.add_space(2.0);
    let r = ui.button(crate::i18n::tr("Set Up Publish Service…"));
    register(ui.ctx(), "publishSetUp", r.rect);
    if r.clicked() {
        open_dialog(app, None);
    }
    ui.data_mut(|d| d.insert_temp(form_id(), form));
}

fn status_line(app: &mut LccApp, ui: &mut egui::Ui, album: u64) {
    let t = Tokens::get(ui.ctx());
    let Ok(st) = app.session.execute("publish.status", &json!({"collection": album})) else { return };
    let n = |k: &str| st.field(k).as_array().map(Vec::len).unwrap_or(0);
    let text = format!(
        "{} {} · {} {} · {} {} · {} {}",
        n("new"),
        crate::i18n::tr("new"),
        n("modified"),
        crate::i18n::tr("modified"),
        n("toRemove"),
        crate::i18n::tr("to remove"),
        n("published"),
        crate::i18n::tr("published")
    );
    ui.label(egui::RichText::new(text).color(t.text_dim).size(note_size(ui, 11.0)));
    let busy = app.tasks.is_running(TASK);
    ui.horizontal(|ui| {
        let r = ui.add_enabled(
            !busy && st.field("pending").as_u64().unwrap_or(0) > 0,
            egui::Button::new(crate::i18n::tr(if busy { "Publishing…" } else { lcc_brand::msgid("Publish") })),
        );
        register(ui.ctx(), "publishNow", r.rect);
        if r.clicked() {
            publish(app, ui.ctx(), album);
        }
        if n("modified") > 0 {
            let r = ui.button(crate::i18n::tr("Mark as Up-to-Date"));
            if r.clicked() {
                let _ = app.run("publish.markUpToDate", json!({"collection": album}));
            }
        }
    });
}

fn kind_label(kind: &str, plugins: &[(String, String)]) -> String {
    match kind {
        lcc_publish::KIND_HARD_DRIVE => crate::i18n::tr("Hard Drive").to_string(),
        lcc_publish::KIND_SFTP => crate::i18n::tr("SFTP Server").to_string(),
        lcc_publish::KIND_IMMICH => "Immich".to_string(),
        k if k.starts_with("plugin:") => {
            plugins.iter().find(|(pk, _)| pk == k).map(|(_, n)| n.clone()).unwrap_or_else(|| crate::i18n::tr("Plug-in").to_string())
        }
        k => k.to_string(),
    }
}

impl Form {
    fn open(&mut self, app: &mut LccApp, svc: Option<&Value>) {
        *self = Form::default();
        let servers = app.session.execute("web.servers", &json!({})).unwrap_or(Value::Null);
        self.servers = servers.as_array().into_iter().flatten().filter_map(|s| s["name"].as_str().map(str::to_string)).collect();
        let st = app.session.execute("immich.status", &json!({})).unwrap_or(Value::Null);
        self.accounts = st
            .field("accounts")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| {
                let id = a["id"].as_str()?.to_string();
                let who = a["userName"].as_str().filter(|u| !u.is_empty()).unwrap_or_default();
                let url = a["url"].as_str().unwrap_or_default();
                Some((id, if who.is_empty() { url.to_string() } else { format!("{who} · {url}") }))
            })
            .collect();
        let pl = app.session.execute("plugin.publishServices", &json!({})).unwrap_or(Value::Null);
        self.plugins = pl
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((p["kind"].as_str()?.to_string(), p["name"].as_str().unwrap_or("Plug-in").to_string())))
            .collect();
        self.immich_send = "rendered".into();
        self.sftp_port = "22".into();
        self.plugin_settings = "{}".into();
        match svc {
            None => {
                self.kind = lcc_publish::KIND_HARD_DRIVE.into();
                self.name = crate::i18n::tr("Hard Drive").to_string();
            }
            Some(svc) => {
                self.editing = svc["id"].as_str().map(str::to_string);
                self.kind = svc["kind"].as_str().unwrap_or_default().to_string();
                self.name = svc["name"].as_str().unwrap_or_default().to_string();
                let st = &svc["settings"];
                let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
                self.dir = s(&st["dir"]);
                match &st["server"] {
                    Value::String(n) => self.sftp_saved = n.clone(),
                    o @ Value::Object(_) => {
                        self.sftp_host = s(&o["host"]);
                        self.sftp_port = o["port"].as_u64().unwrap_or(22).to_string();
                        self.sftp_user = s(&o["user"]);
                        self.sftp_path = s(&o["path"]);
                        self.sftp_key = s(&o["keyFile"]);
                    }
                    _ => {}
                }
                self.immich_account = s(&st["account"]);
                if let Some(x) = st["send"].as_str() {
                    self.immich_send = x.to_string();
                }
                self.delete_removed = st["deleteRemoved"].as_bool().unwrap_or(false);
                self.stack_tops_only = svc["stackTopsOnly"].as_bool().unwrap_or(false);
                if self.kind.starts_with("plugin:") {
                    self.plugin_settings = serde_json::to_string_pretty(st).unwrap_or_else(|_| "{}".into());
                }
            }
        }
        if self.immich_account.is_empty()
            && let Some((id, _)) = self.accounts.first()
        {
            self.immich_account = id.clone();
        }
    }

    fn settings(&self) -> Result<Value, String> {
        Ok(match self.kind.as_str() {
            lcc_publish::KIND_HARD_DRIVE => json!({"dir": self.dir.trim()}),
            lcc_publish::KIND_SFTP if !self.sftp_saved.is_empty() => json!({"server": self.sftp_saved}),
            lcc_publish::KIND_SFTP => {
                let port: u16 = self.sftp_port.trim().parse().map_err(|_| crate::i18n::tr("The port must be a number (1–65535)").to_string())?;
                let mut server = json!({"host": self.sftp_host.trim(), "port": port, "user": self.sftp_user.trim(), "path": self.sftp_path.trim()});
                if !self.sftp_key.trim().is_empty() {
                    *server.field_mut("keyFile") = json!(self.sftp_key.trim());
                }
                json!({"server": server})
            }
            lcc_publish::KIND_IMMICH => json!({"account": self.immich_account, "send": self.immich_send, "deleteRemoved": self.delete_removed}),
            _ => {
                let v: Value =
                    serde_json::from_str(&self.plugin_settings).map_err(|e| format!("{}: {e}", crate::i18n::tr("Settings are not valid JSON")))?;
                if !v.is_object() {
                    return Err(crate::i18n::tr("Settings must be a JSON object").to_string());
                }
                v
            }
        })
    }
}

/// The service's own fields at the top of the Publish Service dialog: kind (fixed once made), name, where it
/// publishes to and how, and whether only the top photo of each stack goes.
fn service_fields(ui: &mut egui::Ui, form: &mut Form) {
    let mut kinds: Vec<String> =
        [lcc_publish::KIND_HARD_DRIVE, lcc_publish::KIND_SFTP, lcc_publish::KIND_IMMICH].iter().map(|k| k.to_string()).collect();
    kinds.extend(form.plugins.iter().map(|(k, _)| k.clone()));
    let before = form.kind.clone();
    ui.add_enabled_ui(form.editing.is_none(), |ui| {
        let r = egui::ComboBox::from_id_salt("publishSetUpKind").selected_text(kind_label(&form.kind, &form.plugins)).show_ui(ui, |ui| {
            for k in &kinds {
                let label = kind_label(k, &form.plugins);
                ui.pick_value(&mut form.kind, k.clone(), label);
            }
        });
        register(ui.ctx(), "publishSetUpKind", r.response.rect);
    });
    if form.kind != before && form.editing.is_none() {
        form.name = kind_label(&form.kind, &form.plugins);
    }
    let r = ui.add(egui::TextEdit::singleline(&mut form.name).hint_text(crate::i18n::tr("Name")));
    crate::access::label(&r, "Name");
    register(ui.ctx(), "publishSetUpName", r.rect);
    match form.kind.as_str() {
        lcc_publish::KIND_HARD_DRIVE => {
            let r = ui.add(egui::TextEdit::singleline(&mut form.dir).hint_text(crate::i18n::tr("Folder (absolute path)")));
            crate::access::label(&r, "Folder (absolute path)");
            register(ui.ctx(), "publishSetUpDir", r.rect);
        }
        lcc_publish::KIND_SFTP => {
            let other = crate::i18n::tr("Other server…").to_string();
            let shown = if form.sftp_saved.is_empty() { other.clone() } else { form.sftp_saved.clone() };
            let r = egui::ComboBox::from_id_salt("publishSetUpServer").selected_text(shown).show_ui(ui, |ui| {
                for s in &form.servers {
                    ui.pick_value(&mut form.sftp_saved, s.clone(), s);
                }
                ui.pick_value(&mut form.sftp_saved, String::new(), other);
            });
            register(ui.ctx(), "publishSetUpServer", r.response.rect);
            if form.sftp_saved.is_empty() {
                ui.horizontal(|ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut form.sftp_host).hint_text(crate::i18n::tr("Host")).desired_width(110.0));
                    crate::access::label(&r, "Host");
                    register(ui.ctx(), "publishSetUpHost", r.rect);
                    let r = ui.add(egui::TextEdit::singleline(&mut form.sftp_port).hint_text(crate::i18n::tr("Port")).desired_width(40.0));
                    crate::access::label(&r, "Port");
                    register(ui.ctx(), "publishSetUpPort", r.rect);
                });
                let r = ui.add(egui::TextEdit::singleline(&mut form.sftp_user).hint_text(crate::i18n::tr("User name")));
                crate::access::label(&r, "User name");
                register(ui.ctx(), "publishSetUpUser", r.rect);
                let r = ui.add(egui::TextEdit::singleline(&mut form.sftp_path).hint_text(crate::i18n::tr("Remote folder")));
                crate::access::label(&r, "Remote folder");
                register(ui.ctx(), "publishSetUpPath", r.rect);
                let r = ui.add(egui::TextEdit::singleline(&mut form.sftp_key).hint_text(crate::i18n::tr("Private key file")));
                crate::access::label(&r, "Private key file");
                register(ui.ctx(), "publishSetUpKey", r.rect);
                let t = Tokens::get(ui.ctx());
                ui.label(
                    egui::RichText::new(crate::i18n::tr("Password logins need a saved server (Web module → Upload Settings)."))
                        .color(t.text_dim)
                        .size(11.0),
                );
            }
        }
        lcc_publish::KIND_IMMICH => {
            if form.accounts.is_empty() {
                let t = Tokens::get(ui.ctx());
                ui.label(
                    egui::RichText::new(crate::i18n::tr("Connect an Immich server first (Settings → Connections).")).color(t.text_dim).size(11.0),
                );
            } else {
                let shown = form.accounts.iter().find(|(id, _)| *id == form.immich_account).map(|(_, l)| l.clone()).unwrap_or_default();
                let r = egui::ComboBox::from_id_salt("publishSetUpAccount").selected_text(shown).show_ui(ui, |ui| {
                    for (id, label) in &form.accounts {
                        ui.pick_value(&mut form.immich_account, id.clone(), label);
                    }
                });
                register(ui.ctx(), "publishSetUpAccount", r.response.rect);
            }
            let sends = [("rendered", "Rendered copies"), ("original", "Originals"), ("both", "Rendered, stacked on originals")];
            let shown = sends.iter().find(|(k, _)| *k == form.immich_send).map(|(_, l)| crate::i18n::tr(l)).unwrap_or_default();
            let r = egui::ComboBox::from_id_salt("publishSetUpSend").selected_text(shown).show_ui(ui, |ui| {
                for (k, l) in sends {
                    ui.pick_value(&mut form.immich_send, k.to_string(), crate::i18n::tr(l));
                }
            });
            register(ui.ctx(), "publishSetUpSend", r.response.rect);
            let r = ui.checkbox(&mut form.delete_removed, crate::i18n::tr("Trash renders taken out of a collection"));
            register(ui.ctx(), "publishSetUpDeleteRemoved", r.rect);
        }
        _ => {
            let r = ui.add(
                egui::TextEdit::multiline(&mut form.plugin_settings).hint_text(crate::i18n::tr("Settings (JSON)")).desired_rows(3).code_editor(),
            );
            register(ui.ctx(), "publishSetUpSettings", r.rect);
            crate::access::label(&r, "Settings (JSON)");
        }
    }
    let r = ui.checkbox(&mut form.stack_tops_only, crate::i18n::tr("Publish only the top photo of each stack"));
    register(ui.ctx(), "publishSetUpStackTops", r.rect);
}

/// Edit Settings… (`svc` the service, from `publish.services`) or Set Up Publish Service… (`None`): the Publish
/// Service dialog, Lightroom Classic's Publishing Manager. The service's own settings, and under them the Export
/// dialog's sections for the copies it sends (a new service starts at JPEG, quality 90, 2048 px, as
/// `publish.createService` does without `export`).
pub(crate) fn open_dialog(app: &mut LccApp, svc: Option<&Value>) {
    let mut form = Form::default();
    form.open(app, svc);
    let export =
        svc.map(|v| v.field("export").clone()).filter(Value::is_object).unwrap_or_else(|| json!({"format": "jpeg", "quality": 90, "longEdge": 2048}));
    // the settings as a run reads them: what is shown is what is sent, and a run's refusal is shown too
    let name = svc.and_then(|v| v.field("name").as_str()).unwrap_or_default();
    let stored = lcc_engine::cmd::publish::read_stored_export(name, &export);
    form.stored_refusal = stored.run.err().map(|e| e.to_string());
    let opts = stored.shown;
    let full_size = opts.resize.is_none();
    let resize = opts.resize.unwrap_or_default();
    let limit_kb = opts.limit_kb.unwrap_or(0);
    let was = crate::panels::dialogs::export_dialog_params(&opts, full_size, &resize, limit_kb);
    app.ui.dialog = Some(crate::state::Dialog::PublishService { form: Box::new(form), opts, full_size, resize, limit_kb, was });
}

/// `dialog.publishService {service?}`: the dialog for the service with that id or name, or for a new one.
pub(crate) fn open_dialog_for(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let Some(want) = p.field("service").as_str() else {
        open_dialog(app, None);
        return Ok(Value::Null);
    };
    let list = app.session.execute("publish.services", &json!({})).map_err(|e| e.to_string())?;
    let svc = list
        .field("services")
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s.field("id").as_str() == Some(want) || s.field("name").as_str().is_some_and(|n| n.eq_ignore_ascii_case(want)))
        .cloned()
        .ok_or_else(|| format!("no publish service `{want}`"))?;
    open_dialog(app, Some(&svc));
    Ok(json!({"service": svc.field("id")}))
}

/// The Publish Service dialog's body: the service's fields, then the export settings (not where to: the service
/// decides that, nor what to do after: a publish has no post-processing).
pub(crate) fn dialog_body(app: &mut LccApp, ui: &mut egui::Ui, form: &mut Form, export: crate::panels::dialogs::ExportForm<'_>) {
    if let Some(why) = &form.stored_refusal {
        let r = ui.colored_label(ui.visuals().warn_fg_color, why);
        register(ui.ctx(), "publishSetUpRefusal", r.rect);
        ui.add_space(6.0);
    }
    service_fields(ui, form);
    ui.add_space(6.0);
    crate::dialog_frame::form(ui, 150.0, |ui| {
        crate::panels::dialogs::export_settings(app, ui, export, false, crate::panels::export_metadata::Place::Publish)
    });
}

/// Save (or Create): `publish.updateService` / `publish.createService` with the service's settings and the export
/// settings. When Save changed the export settings (`was`: as the dialog opened) of a service with published
/// photos, the Republish Photos? question follows, as in Lightroom Classic.
pub(crate) fn dialog_confirm(app: &mut LccApp, form: &Form, export: Value, was: &Value) -> Result<Value, String> {
    let settings = form.settings()?;
    match &form.editing {
        Some(id) => {
            let svc = app.run(
                "publish.updateService",
                json!({"service": id, "name": form.name.trim(), "settings": settings, "stackTopsOnly": form.stack_tops_only, "export": export}),
            )?;
            let photos: usize =
                svc.field("collections").as_array().into_iter().flatten().filter_map(|c| c.field("published").as_u64()).sum::<u64>() as usize;
            // a moved service has forgotten its links: nothing published is left to send again
            if export != *was && photos > 0 {
                let name = svc.field("name").as_str().unwrap_or_default().to_string();
                app.ui.dialog = Some(crate::state::Dialog::PublishRepublish { service: id.clone(), name, photos });
            }
            Ok(svc)
        }
        None => app.run(
            "publish.createService",
            json!({"kind": form.kind, "name": form.name.trim(), "settings": settings, "stackTopsOnly": form.stack_tops_only, "export": export}),
        ),
    }
}

/// Republish All: every published photo of the service's collections counts as modified, so the next publish
/// sends it again with the new settings (`publish.markToRepublish`).
pub(crate) fn republish_all(app: &mut LccApp, service: &str) -> Result<Value, String> {
    let list = app.session.execute("publish.services", &json!({})).map_err(|e| e.to_string())?;
    let svc = list.field("services").as_array().into_iter().flatten().find(|s| s.field("id").as_str() == Some(service)).cloned();
    let albums: Vec<u64> =
        svc.iter().flat_map(|s| s.field("collections").as_array().cloned().unwrap_or_default()).filter_map(|c| c.field("album").as_u64()).collect();
    let mut marked = 0;
    for album in albums {
        let st = app.run("publish.status", json!({"collection": album}))?;
        let ids = st.field("published").clone();
        if ids.as_array().is_some_and(|a| !a.is_empty()) {
            marked += app.run("publish.markToRepublish", json!({"collection": album, "ids": ids}))?.field("marked").as_u64().unwrap_or(0);
        }
    }
    Ok(json!({"marked": marked}))
}

/// The dialog's title.
pub(crate) fn dialog_title(form: &Form) -> &'static str {
    if form.editing.is_some() { "Edit Publish Service" } else { "New Publish Service" }
}

/// The dialog's confirm button.
pub(crate) fn dialog_ok(form: &Form) -> &'static str {
    if form.editing.is_some() { "Save" } else { "Create" }
}

/// `publish.now`: publish the published collection on screen (the left panel's Publish button and the grid's, where
/// Lightroom Classic has them; the Publish Services panel's own buttons publish the collection they belong to).
pub(crate) fn now(app: &mut LccApp) -> Result<Value, String> {
    let on = lcc_engine::cmd::publish::on_screen(&app.session).ok_or_else(|| "not in a published collection".to_string())?;
    // the app's own context: a fresh one's repaints reach no window
    let ctx = app.tasks.repaint.clone().unwrap_or_default();
    publish(app, &ctx, on.album.0);
    Ok(json!({"collection": on.album.0}))
}

/// Whether `publish.now` can run: a published collection on screen with photos waiting, and no publish running
/// (asked every frame: [`lcc_engine::cmd::publish::on_screen`] neither reads the disk nor counts again).
pub(crate) fn now_enabled(app: &LccApp) -> bool {
    !app.tasks.is_running(TASK) && lcc_engine::cmd::publish::on_screen(&app.session).is_some_and(|o| o.pending > 0)
}

pub fn publish(app: &mut LccApp, ctx: &egui::Context, album: u64) {
    if app.tasks.is_running(TASK) {
        app.toast(ctx, crate::i18n::tr("A publish is already running"));
        return;
    }
    let mut plan = match lcc_engine::cmd::publish::plan(&mut app.session, lcc_catalog::AlbumId(album)) {
        Ok(p) => p,
        Err(e) => return app.toast_error(ctx, e.to_string()),
    };
    // the privacy choices as the library has them as the run starts (FX-243)
    plan.refresh_privacy(&app.session);
    if plan.is_empty() && plan.failed.is_empty() {
        return app.toast(ctx, crate::i18n::tr("Nothing to publish"));
    }
    // the photos sent are recorded while the run goes on (`pump`), so the grid's sections follow photo by photo
    let live = plan.live.clone();
    // two tasks: the photos are sent and then recorded here, and only then is the service told the run is over, so
    // a `finish` that Quit Anyway cuts off loses no link
    let work = move |task: lcc_engine::activity::TaskHandle| plan.send_tracked(&task);
    let sent = |app: &mut LccApp, ctx: &egui::Context, sent: lcc_engine::cmd::publish::Sent| {
        // what the pump hasn't recorded yet is recorded below, with the sidecars and Immich links
        app.publish_live = None;
        // links that can't be saved are told in the report; the service still hears the run is over
        let warnings = match lcc_engine::cmd::publish::record(&mut app.session, &sent.out) {
            Ok(w) => w,
            Err(e) => vec![format!("the links couldn't be saved: {e}")],
        };
        let finish = crate::tasks::spawn(
            app,
            TASK,
            crate::tasks::Row::Show(
                "publish",
                lcc_engine::activity::Cancel::MustFinish("the service is being told the run is over; the photos are already recorded"),
            ),
            move || sent.finish(),
            move |app: &mut LccApp, ctx: &egui::Context, out: lcc_engine::cmd::publish::Outcome| {
                show_result(app, ctx, lcc_engine::cmd::publish::report(&out, warnings));
            },
        );
        if let Err(e) = finish {
            app.toast_error(ctx, e);
        }
    };
    match crate::tasks::spawn_tracked(app, TASK, "publish", Default::default(), work, sent) {
        Ok(_) => app.publish_live = Some((live, ctx.input(|i| i.time))),
        Err(e) => app.toast_error(ctx, e),
    }
}

/// How often a running publish's sent photos are recorded: each record changes the catalog, and the counts of the
/// collections on screen follow it, so not every frame.
const LIVE_EVERY_S: f64 = 1.0;

/// While a publish runs: record the photos it has sent, at most once a second, so the published collection's sections
/// (New, Modified, Published, Deleted to Remove) and the Publish Services counts follow the run photo by photo, as in
/// Lightroom Classic. The rest is recorded when the run's photos are all sent.
pub fn pump(app: &mut LccApp, ctx: &egui::Context) {
    let Some((live, at)) = app.publish_live.clone() else { return };
    let now = ctx.input(|i| i.time);
    if now - at < LIVE_EVERY_S {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(LIVE_EVERY_S - (now - at)));
        return;
    }
    if live.waiting() == 0 {
        app.publish_live = Some((live, now));
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(LIVE_EVERY_S));
        return;
    }
    match lcc_engine::cmd::publish::record_live(&mut app.session, &live) {
        Ok(_) => ctx.request_repaint(),
        // left waiting: the run's end records them
        Err(e) => log::warn!("publish: recording the photos sent so far: {e}"),
    }
    app.publish_live = Some((live, now));
}

/// The toast a finished run leaves: what it published, removed and failed, its warnings, its address.
fn show_result(app: &mut LccApp, ctx: &egui::Context, r: Value) {
    let (msg, is_error) = result_message(&r);
    if is_error {
        app.toast_error(ctx, msg);
    } else {
        app.toast(ctx, msg);
    }
}

/// The text of a finished run's toast and whether it is an error: a photo that failed, or a warning (the service's last
/// step failed (`publish.end`), a record couldn't be saved, a render left something out: how many, and the first, as
/// every app notice says an export's warnings, [`crate::export_task::warnings_note`]).
pub(crate) fn result_message(r: &Value) -> (String, bool) {
    let (p, rm, f) = (
        r.field("published").as_array().map(Vec::len).unwrap_or(0),
        r.field("removed").as_array().map(Vec::len).unwrap_or(0),
        r.field("failed").as_array().map(Vec::len).unwrap_or(0),
    );
    let mut msg = format!("{} {p} · {} {rm}", crate::i18n::tr("Published"), crate::i18n::tr("removed"));
    if f > 0 {
        let first = r.field("failed")[0].field("error").as_str().unwrap_or_default();
        msg.push_str(&format!(" · {} {f}: {first}", crate::i18n::tr("failed")));
    }
    let warnings: Vec<String> = lcc_engine::export_warnings::warnings_of(r).into_iter().filter(|w| !w.is_empty()).collect();
    msg.push_str(&crate::export_task::warnings_note(&warnings));
    if let Some(url) = r.field("url").as_str().filter(|u| !u.is_empty()) {
        msg.push('\n');
        msg.push_str(&crate::i18n::tr_format!("The collection is at {url}", url = url));
    }
    (msg, f > 0 || !warnings.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Publish Service dialog reads a service's stored export settings as a publish run does (one function,
    /// `read_stored_export`): on the same stored settings the dialog shows what the run sends, and where the run refuses (a
    /// key this version doesn't know) the dialog opens the settings all the same and shows the run's own refusal over them.
    #[test]
    fn the_publish_dialog_and_the_run_read_stored_export_settings_alike() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-publish-stored");
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 120, 150, 255]; 64] };
        let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
        let photo = src.join("p0.png");
        std::fs::write(&photo, png).unwrap();
        let mut session = lcc_engine::Session::new().with_fs();
        session.open_library(dir.join("lib"), false).unwrap();
        let app = LccApp::new(session, crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1400.0, 1000.0], 1.0);
        let ids = h.app.run("library.import", json!({"paths": [photo.to_string_lossy()]})).unwrap()["imported"].clone();
        let out = dir.join("out");
        h.app
            .run("publish.createService", json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "naming": "{name}"}}))
            .unwrap();
        h.app.run("library.select", json!({"ids": ids})).unwrap();
        let coll =
            h.app.run("publish.createCollection", json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"].clone();
        let file = dir.join("lib").join("publish.json");
        let t = std::time::Duration::from_secs(10);
        // what the dialog says of the stored settings, and what a run does with them
        let both = |h: &mut crate::headless::Headless, edit: &dyn Fn(&mut Value)| {
            let mut cfg: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            edit(&mut cfg["services"][0]["export"]);
            std::fs::write(&file, serde_json::to_vec(&cfg).unwrap()).unwrap();
            h.app.ui.dialog = None;
            h.request("engine.execute", json!({"command": "dialog.publishService", "params": {"service": "Disk"}}), t);
            let Some(crate::state::Dialog::PublishService { form, opts, .. }) = &h.app.ui.dialog else { panic!("the dialog is open") };
            let (refusal, opts) = (form.stored_refusal.clone(), opts.clone());
            h.app.ui.dialog = None;
            (refusal, opts, h.app.run("publish.run", json!({"collection": coll})))
        };
        // settings this version knows: shown as they are, and the run sends under them
        let (refusal, opts, run) = both(&mut h, &|x| *x = json!({"format": "jpeg", "naming": "{name}", "quality": 77}));
        assert_eq!((refusal, opts.quality), (None, 77));
        assert!(run.is_ok(), "{run:?}");
        // a key it does not know, at the top and in the watermark: the run refuses, naming it, and the dialog opens the
        // known settings with that same text
        for (unknown, edit) in [
            ("removeLocationInfoV2", Box::new(|x: &mut Value| x["removeLocationInfoV2"] = json!(true)) as Box<dyn Fn(&mut Value)>),
            ("fromANewerVersion", Box::new(|x: &mut Value| x["watermark"] = json!({"text": "c", "fromANewerVersion": 1}))),
        ] {
            let (refusal, opts, run) = both(&mut h, &*edit);
            let why = run.expect_err("the run refuses");
            assert!(why.contains(unknown), "{why}");
            assert_eq!(refusal.as_deref(), Some(why.as_str()), "the dialog shows the run's own refusal ({unknown})");
            assert_eq!(opts.format, lcc_engine::export::ExportFormat::Jpeg, "the known settings are shown for editing");
        }
        // the depth a format doesn't have (issue 1952): dropped by both, not a refusal
        let (refusal, opts, run) = both(&mut h, &|x| {
            *x = json!({"format": "jpeg", "naming": "{name}", "bitDepth": 16});
        });
        assert_eq!((refusal, opts.bit_depth), (None, None));
        assert!(run.is_ok(), "{run:?}");
    }

    /// A finished run's notice says what the renders left out and what the service could not finish, as every app notice
    /// says an export's warnings (how many, and the first), and is an error when a photo failed or anything was left out.
    #[test]
    fn a_publish_runs_notice_says_its_warnings_as_every_notice_does() {
        let run = |warnings: &[&str], failed: usize| {
            let warnings: Vec<String> = warnings.iter().map(|w| w.to_string()).collect();
            let failed: Vec<Value> = (0..failed).map(|i| json!({"id": i, "error": "no file"})).collect();
            result_message(&lcc_engine::export_warnings::with_warnings(
                json!({"published": [{"id": 1}], "removed": [], "failed": failed, "cancelled": false}),
                &warnings,
            ))
        };
        let (clean, is_error) = run(&[], 0);
        assert!(!is_error && !clean.contains("warning"), "{clean}");
        let (one, is_error) = run(&["the service couldn't finish the run: no route"], 0);
        assert!(is_error, "a warning is an error notice");
        assert_eq!(one, format!("{clean} · 1 warning: the service couldn't finish the run: no route"));
        let (many, _) = run(&["the service couldn't finish the run: no route", "p0.jpg: cut", ""], 0);
        assert_eq!(many, format!("{clean} · 2 warnings: the service couldn't finish the run: no route"), "an empty warning is not one");
        let (failed, is_error) = run(&[], 1);
        assert!(is_error && failed.contains("no file") && !failed.contains("warning"), "{failed}");
    }

    /// In a published collection, Export… at the bottom of the left panel gives way to Publish, and the grid's title row
    /// names the service and has a Publish button, as Lightroom Classic has them; both publish the collection on screen
    /// and are greyed out when nothing waits. Elsewhere the bar is Import… and Export….
    #[test]
    fn a_published_collection_on_screen_has_publish_buttons() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-publish-button");
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let mut paths = Vec::new();
        for i in 0..2u8 {
            let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 120 + i * 40, 150, 255]; 64] };
            let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
            let p = src.join(format!("p{i}.png"));
            std::fs::write(&p, png).unwrap();
            paths.push(p.to_string_lossy().to_string());
        }
        let mut session = lcc_engine::Session::new().with_fs();
        session.open_library(dir.join("lib"), false).unwrap();
        let app = LccApp::new(session, crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1400.0, 1000.0], 1.0);
        let ids = h.app.run("library.import", json!({"paths": paths})).unwrap()["imported"].clone();
        let out = dir.join("out");
        h.app.run("publish.createService", json!({"name": "Web Disk", "dir": out.to_string_lossy()})).unwrap();
        h.app.run("library.select", json!({"ids": ids})).unwrap();
        let coll =
            h.app.run("publish.createCollection", json!({"service": "Web Disk", "name": "Portfolio", "addSelected": true})).unwrap()["collection"]
                .as_u64()
                .unwrap();
        let plain = h.app.run("album.create", json!({"name": "Plain"})).unwrap()["id"].as_u64().unwrap();

        let t = std::time::Duration::from_secs(20);
        h.settle(std::time::Duration::from_secs(120));
        h.request("engine.execute", json!({"command": "module.library", "params": {}}), t);
        h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true, "right": "none"}), t);
        let shown = |h: &mut crate::headless::Headless, source: u64| {
            h.app.run("library.source", json!({"kind": "album", "id": source})).unwrap();
            for _ in 0..4 {
                h.step();
            }
            let has = |id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
            (has("button:leftBar-publish"), has("button:leftBar-export"), has("button:gridPublish"), has("grid:service"))
        };
        assert_eq!(shown(&mut h, plain), (false, true, false, false), "a plain collection: Import… and Export…, no Publish");
        assert_eq!(shown(&mut h, coll), (true, false, true, true), "a published collection: Publish in both places, and the service");
        assert!(crate::menus::ui_enabled(&h.app, "publish.now"), "two new photos wait");
        assert_eq!(lcc_engine::cmd::publish::on_screen(&h.app.session).map(|o| o.service_name), Some("Web Disk".into()));

        h.app.run("publish.now", json!({})).unwrap();
        let ctx = h.view.ctx.clone();
        assert!(crate::tasks::wait(&mut h.app, &ctx, std::time::Duration::from_secs(120)), "the publish finishes");
        let st = h.app.run("publish.status", json!({"collection": coll})).unwrap();
        assert_eq!(st["published"].as_array().map(Vec::len), Some(2), "{st}");
        assert!(!crate::menus::ui_enabled(&h.app, "publish.now"), "nothing waits: greyed out");
        assert_eq!(shown(&mut h, coll), (true, false, true, true), "still shown, greyed out");
    }

    #[test]
    fn form_settings_per_kind() {
        let mut f = Form { kind: "sftp".into(), sftp_host: " h ".into(), sftp_port: "2222".into(), sftp_user: "u".into(), ..Form::default() };
        assert_eq!(f.settings().unwrap()["server"]["port"], 2222);
        f.sftp_port = "x".into();
        assert!(f.settings().is_err());
        f.sftp_saved = "Saved".into();
        assert_eq!(f.settings().unwrap(), json!({"server": "Saved"}));
        let f = Form { kind: "immich".into(), immich_account: "a1".into(), immich_send: "both".into(), ..Form::default() };
        assert_eq!(f.settings().unwrap()["send"], "both");
        let mut f = Form { kind: "plugin:demo".into(), plugin_settings: "[1]".into(), ..Form::default() };
        assert!(f.settings().is_err());
        f.plugin_settings = r#"{"a": 1}"#.into();
        assert_eq!(f.settings().unwrap()["a"], 1);
    }

    /// A collection name too long for the panel is cut before its count, as in the Collections panel, so the two
    /// never overlap; a short name is drawn whole.
    #[test]
    fn a_long_collection_name_is_cut_before_its_count() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-publish-long-name");
        let mut session = lcc_engine::Session::new().with_fs();
        session.open_library(dir.join("lib"), false).unwrap();
        let app = LccApp::new(session, crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1400.0, 1000.0], 1.0);
        let out = dir.join("out");
        h.app.run("publish.createService", json!({"name": "Web", "dir": out.to_string_lossy()})).unwrap();
        let long = "Chinese Garden of Friendship - December 2026 - a name far too long for the side panel to hold";
        let mut made = Vec::new();
        for name in [long, "Short"] {
            made.push(h.app.run("publish.createCollection", json!({"service": "Web", "name": name})).unwrap()["collection"].as_u64().unwrap());
        }
        let t = std::time::Duration::from_secs(20);
        h.settle(std::time::Duration::from_secs(120));
        h.request("engine.execute", json!({"command": "module.library", "params": {}}), t);
        h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true, "right": "none"}), t);
        h.request("engine.execute", json!({"command": "panel.solo", "params": {"on": true}}), t);
        crate::panels::classic::set_open(&mut h.app, PanelId::Publish, false);
        crate::panels::classic::set_open(&mut h.app, PanelId::Publish, true);
        for _ in 0..4 {
            h.step();
        }
        let rect = |h: &crate::headless::Headless, id: String| h.app.widgets.iter().find(|(w, _)| *w == id).map(|(_, r)| *r);
        for album in &made {
            let name = rect(&h, format!("publishCollectionName:{album}")).expect("the name is drawn");
            let count = rect(&h, format!("publishCollectionCount:{album}")).expect("the count is drawn");
            assert!(name.right() < count.left(), "collection {album}: the name ({name:?}) runs into the count ({count:?})");
        }
        let row = rect(&h, format!("publishCollection:{}", made[0])).unwrap();
        let long_name = rect(&h, format!("publishCollectionName:{}", made[0])).unwrap();
        assert!(long_name.width() < row.width(), "the long name is cut: {long_name:?} in {row:?}");
        let short = rect(&h, format!("publishCollectionName:{}", made[1])).unwrap();
        assert!(short.width() > 10.0, "a short name is drawn whole");
    }

    /// The Publish Services panel lists a service's collections by name, accents not counting first, each with the
    /// Collections panel's icon: smart or plain.
    #[test]
    fn published_collections_are_listed_by_name_with_their_kind() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-publish-order");
        let mut session = lcc_engine::Session::new().with_fs();
        session.open_library(dir.join("lib"), false).unwrap();
        let app = LccApp::new(session, crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1400.0, 1000.0], 1.0);
        let out = dir.join("out");
        h.app.run("publish.createService", json!({"name": "Web", "dir": out.to_string_lossy()})).unwrap();
        let mut made = Vec::new();
        for (name, smart) in [("Zaragoza", false), ("Óscar", false), ("Pablo", true)] {
            let mut p = json!({"service": "Web", "name": name});
            if smart {
                p["rules"] = json!({"rating": 3, "ratingOp": "atLeast"});
            }
            made.push((name, smart, h.app.run("publish.createCollection", p).unwrap()["collection"].as_u64().unwrap()));
        }
        let t = std::time::Duration::from_secs(20);
        h.settle(std::time::Duration::from_secs(120));
        h.request("engine.execute", json!({"command": "module.library", "params": {}}), t);
        h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true, "right": "none"}), t);
        // solo: the other panels on that side fold, so Publish Services is on screen
        h.request("engine.execute", json!({"command": "panel.solo", "params": {"on": true}}), t);
        crate::panels::classic::set_open(&mut h.app, PanelId::Publish, false);
        crate::panels::classic::set_open(&mut h.app, PanelId::Publish, true);
        for _ in 0..4 {
            h.step();
        }
        let rect = |id: String| h.app.widgets.iter().find(|(w, _)| *w == id).map(|(_, r)| *r);
        let mut rows: Vec<(f32, &str)> = made
            .iter()
            .map(|(name, _, album)| (rect(format!("publishCollection:{album}")).unwrap_or_else(|| panic!("no row for {name}")).top(), *name))
            .collect();
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(rows.iter().map(|r| r.1).collect::<Vec<_>>(), ["Óscar", "Pablo", "Zaragoza"], "by name, Ó with the O's");
        for (name, smart, album) in &made {
            let kind = if *smart { "smart" } else { "plain" };
            assert!(rect(format!("publishCollectionIcon:{album}:{kind}")).is_some(), "{name} shows the {kind} collection icon");
        }
    }

    /// Create Smart Published Collection… opens the rule editor for the service; Create makes a smart collection in the
    /// service's set that the service publishes, and its rules then open in the same editor.
    #[test]
    fn a_smart_published_collection_is_made_in_the_rule_editor() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-smart-published");
        let mut session = lcc_engine::Session::new().with_fs();
        session.open_library(dir.join("lib"), false).unwrap();
        let mut app = LccApp::new(session, Default::default());
        let out = dir.join("out");
        let svc = app.run("publish.createService", json!({"name": "Web", "dir": out.to_string_lossy()})).unwrap();
        let (sid, set) = (svc["id"].as_str().unwrap().to_string(), svc["set"].as_u64().unwrap());

        app.run("dialog.smartAlbum", json!({"service": sid})).unwrap();
        let Some(mut dlg) = app.ui.dialog.take() else { panic!("no rule editor") };
        let crate::state::Dialog::SmartRules { id: None, name, rules, publish, .. } = &mut dlg else { panic!("not a new smart collection: {dlg:?}") };
        assert_eq!(publish.as_deref(), Some(sid.as_str()), "the editor is for the service");
        *name = "Best".into();
        *rules = serde_json::from_value(json!({"rules": [{"field": "rating", "op": "gte", "value": 4}]})).unwrap();
        crate::panels::dialogs::confirm_dialog(&mut app, &dlg).unwrap();

        let list = app.run("publish.services", json!({})).unwrap();
        let colls = list["services"][0]["collections"].as_array().cloned().unwrap_or_default();
        let album = colls.iter().find(|c| c["name"] == "Best").and_then(|c| c["album"].as_u64()).expect("published by the service");
        let made = app.session.catalog.album(lcc_catalog::AlbumId(album)).unwrap();
        assert!(made.is_smart(), "it keeps its rules");
        assert_eq!(made.parent, Some(lcc_catalog::AlbumId(set)), "in the service's collection set");

        // Edit Smart Collection… on it opens its rules
        app.run("dialog.smartAlbum", json!({"id": album})).unwrap();
        assert!(matches!(&app.ui.dialog, Some(crate::state::Dialog::SmartRules { id: Some(id), name, .. }) if *id == album && name == "Best"));
    }

    /// Edit Settings… and Set Up Publish Service… open the Publish Service dialog (Lightroom Classic's Publishing
    /// Manager): the service's own settings and, under them, the export settings of what it sends, which Save keeps.
    #[test]
    fn the_publish_service_dialog_edits_the_service_and_its_export_settings() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-publish-dialog");
        let mut session = lcc_engine::Session::new().with_fs();
        session.open_library(dir.join("lib"), false).unwrap();
        let app = LccApp::new(session, crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1400.0, 1000.0], 1.0);
        let out = dir.join("out");
        let export = json!({"format": "jpeg", "quality": 80, "longEdge": 1000});
        h.app.run("publish.createService", json!({"name": "Web Disk", "dir": out.to_string_lossy(), "export": export})).unwrap();
        let t = std::time::Duration::from_secs(20);
        h.settle(std::time::Duration::from_secs(120));

        // the service's settings and its export settings, as saved
        h.request("engine.execute", json!({"command": "dialog.publishService", "params": {"service": "Web Disk"}}), t);
        for _ in 0..3 {
            h.step();
        }
        let Some(crate::state::Dialog::PublishService { form, opts, full_size, resize, .. }) = h.app.ui.dialog.clone() else {
            panic!("the dialog opens: {:?}", h.app.ui.dialog)
        };
        assert_eq!((form.editing.is_some(), form.name.as_str(), form.dir.as_str()), (true, "Web Disk", &*out.to_string_lossy()));
        assert_eq!((opts.quality, full_size), (80, false));
        assert_eq!((resize.mode, resize.value), (lcc_engine::export::ResizeMode::LongEdge, 1000.0));
        let has = |h: &crate::headless::Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
        assert!(has(&h, "publishSetUpStackTops") && has(&h, "section:exportFileSettings"), "the service's fields and the export sections");
        assert!(!has(&h, "section:exportLocation"), "no Export Location: the service decides where");

        // change both halves and Save
        if let Some(crate::state::Dialog::PublishService { form, opts, full_size, .. }) = h.app.ui.dialog.as_mut() {
            form.stack_tops_only = true;
            opts.quality = 60;
            *full_size = true;
        }
        h.request("ui.dialog.confirm", json!({}), t);
        assert!(h.app.ui.dialog.is_none(), "Save closes it: nothing published, so nothing to ask");
        let svc = h.app.run("publish.services", json!({})).unwrap()["services"][0].clone();
        assert_eq!((svc["stackTopsOnly"].clone(), svc["export"]["quality"].clone()), (json!(true), json!(60)), "{svc}");
        assert_eq!(svc["export"]["longEdge"], json!(0), "full size: {svc}");
        assert_eq!(svc["settings"]["dir"], json!(out.to_string_lossy()));

        // an error keeps the dialog and its choices
        h.request("engine.execute", json!({"command": "dialog.publishService", "params": {"service": "Web Disk"}}), t);
        if let Some(crate::state::Dialog::PublishService { form, .. }) = h.app.ui.dialog.as_mut() {
            form.dir = "relative/folder".into();
        }
        h.request("ui.dialog.confirm", json!({}), t);
        assert!(matches!(&h.app.ui.dialog, Some(crate::state::Dialog::PublishService { form, .. }) if form.dir == "relative/folder"));
        h.request("ui.dialog.cancel", json!({}), t);

        // with a photo published, changed export settings ask to send it again (Lightroom Classic's question)
        let src = dir.join("p0.png");
        let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 120, 150, 255]; 64] };
        std::fs::write(&src, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap()).unwrap();
        let ids = h.app.run("library.import", json!({"paths": [src.to_string_lossy()]})).unwrap()["imported"].clone();
        h.app.run("library.select", json!({"ids": ids})).unwrap();
        let coll = h.app.run("publish.createCollection", json!({"service": "Web Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
            .as_u64()
            .unwrap();
        h.app.run("publish.run", json!({"collection": coll})).unwrap();
        let status = |h: &mut crate::headless::Headless| h.app.run("publish.status", json!({"collection": coll})).unwrap();
        assert_eq!(status(&mut h)["published"], ids);
        let change_quality = |h: &mut crate::headless::Headless, q: u8| {
            h.request("engine.execute", json!({"command": "dialog.publishService", "params": {"service": "Web Disk"}}), t);
            if let Some(crate::state::Dialog::PublishService { opts, .. }) = h.app.ui.dialog.as_mut() {
                opts.quality = q;
            }
            h.request("ui.dialog.confirm", json!({}), t);
        };
        // Save without a change: no question
        change_quality(&mut h, 60);
        assert!(h.app.ui.dialog.is_none(), "unchanged: {:?}", h.app.ui.dialog);
        // Leave As-Is: what was published stays published
        change_quality(&mut h, 70);
        assert!(matches!(&h.app.ui.dialog, Some(crate::state::Dialog::PublishRepublish { photos: 1, .. })), "{:?}", h.app.ui.dialog);
        h.request("ui.dialog.cancel", json!({}), t);
        assert_eq!(status(&mut h)["published"], ids);
        // Republish All: it is modified, for the next publish
        change_quality(&mut h, 75);
        h.request("ui.dialog.confirm", json!({}), t);
        assert!(h.app.ui.dialog.is_none());
        assert_eq!(status(&mut h)["modified"], ids);

        // Set Up Publish Service… opens it for a new service, at JPEG, 2048 px
        h.request("engine.execute", json!({"command": "dialog.publishService", "params": {}}), t);
        let Some(crate::state::Dialog::PublishService { form, full_size, resize, .. }) = h.app.ui.dialog.clone() else { panic!("a new one") };
        assert_eq!((form.editing, full_size, resize.mode, resize.value), (None, false, lcc_engine::export::ResizeMode::LongEdge, 2048.0));
    }
}
