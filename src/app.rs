use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui;

use crate::browse::{self, Listing, Node};
use crate::config::{self, Config, Server};
use crate::ssh;
use laits_backup::index::Store;

/// Directory tree for one server, as shown in the central panel.
#[derive(Default)]
struct Tree {
    nodes: Vec<Node>,
    loading: bool,
    error: Option<String>,
    /// Scan time of the directory index this tree was loaded from, if any.
    indexed_at: Option<i64>,
}

/// Result of a background connection test: (server id, outcome).
type TestResult = (String, Result<(), String>);

/// Draw directory checkboxes. Checking a node that has not been listed queues
/// a listing (pushed to `requests`); children are drawn only while the parent
/// is checked.
fn draw_tree(ui: &mut egui::Ui, nodes: &mut [Node], depth: usize, requests: &mut Vec<String>) {
    for node in nodes.iter_mut() {
        let label = node.label().to_string();
        ui.horizontal(|ui| {
            ui.add_space(depth as f32 * 20.0);
            let changed = ui.checkbox(&mut node.checked, label).changed();
            // Checked nodes list their children automatically. A failed listing
            // is retried only when the user clicks the box again.
            let wants_listing = node.checked && node.children.is_none() && !node.loading;
            if wants_listing && (node.error.is_none() || changed) {
                node.loading = true;
                node.error = None;
                requests.push(node.path.clone());
            }
            if node.loading {
                ui.spinner();
            }
            if let Some(err) = &node.error {
                ui.colored_label(egui::Color32::RED, err);
            }
        });
        if node.checked
            && let Some(children) = node.children.as_mut()
        {
            draw_tree(ui, children, depth + 1, requests);
        }
    }
}

/// A clickable computer icon with the hostname underneath.
fn computer_tile(ui: &mut egui::Ui, host: &str, selected: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(120.0, 110.0), egui::Sense::click());
    let visuals = ui.style().interact_selectable(&response, selected);
    let painter = ui.painter_at(rect);

    if selected || response.hovered() {
        painter.rect_filled(rect, 6.0, visuals.weak_bg_fill);
    }

    let cx = rect.center().x;
    let color = visuals.fg_stroke.color;
    // Monitor: outer frame, screen, stand and base.
    let frame = egui::Rect::from_min_size(egui::pos2(cx - 32.0, rect.top() + 14.0), egui::vec2(64.0, 46.0));
    painter.rect_filled(frame, 4.0, color);
    let screen = frame.shrink(4.0);
    painter.rect_filled(screen, 2.0, visuals.bg_fill);
    let stand = egui::Rect::from_min_size(egui::pos2(cx - 6.0, frame.bottom()), egui::vec2(12.0, 8.0));
    painter.rect_filled(stand, 0.0, color);
    let base = egui::Rect::from_min_size(egui::pos2(cx - 18.0, frame.bottom() + 8.0), egui::vec2(36.0, 4.0));
    painter.rect_filled(base, 2.0, color);

    let label: String = if host.chars().count() > 16 {
        host.chars().take(15).chain(std::iter::once('…')).collect()
    } else {
        host.to_string()
    };
    painter.text(
        egui::pos2(cx, rect.bottom() - 6.0),
        egui::Align2::CENTER_BOTTOM,
        label,
        egui::FontId::proportional(13.0),
        visuals.text_color(),
    );
    response
}

#[derive(Default)]
struct AddForm {
    name: String,
    host: String,
    user: String,
    port: String,
    error: Option<String>,
}

pub struct BackupApp {
    config: Config,
    selected: Option<String>,
    /// Server currently shown in the "finish setup" window.
    setup_id: Option<String>,
    add_form: Option<AddForm>,
    delete_id: Option<String>,
    testing: HashSet<String>,
    result_tx: Sender<TestResult>,
    result_rx: Receiver<TestResult>,
    trees: HashMap<String, Tree>,
    listing_tx: Sender<(String, Listing)>,
    listing_rx: Receiver<(String, Listing)>,
    status: Option<(String, bool)>, // (message, is_error)
    /// URL of the directory index database, when it is configured and reachable.
    db_url: Option<String>,
}

impl BackupApp {
    pub fn new() -> Self {
        let (result_tx, result_rx) = mpsc::channel();
        let (listing_tx, listing_rx) = mpsc::channel();
        let (config, mut status) = match Config::load() {
            Ok(c) => (c, None),
            Err(e) => (Config::default(), Some((e, true))),
        };
        let db_url = match config::load_db_config() {
            Ok(Some(db)) => match Store::connect(&db.url) {
                Ok(_) => Some(db.url),
                Err(e) => {
                    status = Some((format!("Directory index unavailable, using live listing: {e}"), false));
                    None
                }
            },
            Ok(None) => None,
            Err(e) => {
                status = Some((format!("Directory index unavailable, using live listing: {e}"), false));
                None
            }
        };
        Self {
            config,
            selected: None,
            setup_id: None,
            add_form: None,
            delete_id: None,
            testing: HashSet::new(),
            result_tx,
            result_rx,
            trees: HashMap::new(),
            listing_tx,
            listing_rx,
            status,
            db_url,
        }
    }

    fn server(&self, id: &str) -> Option<&Server> {
        self.config.servers.iter().find(|s| s.id == id)
    }

    fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status = Some((msg.into(), is_error));
    }

    fn save(&mut self) {
        if let Err(e) = self.config.save() {
            self.set_status(format!("Could not save config: {e}"), true);
        }
    }

    /// Start a connection test on a worker thread so the UI never blocks on ssh.
    fn start_test(&mut self, id: &str) {
        let Some(server) = self.server(id).cloned() else {
            return;
        };
        if !self.testing.insert(id.to_string()) {
            return; // already running
        }
        let tx = self.result_tx.clone();
        let id = id.to_string();
        thread::spawn(move || {
            let outcome = ssh::test_connection(&server);
            let _ = tx.send((id, outcome));
        });
    }

    /// Apply finished connection tests to the server list.
    fn poll_tests(&mut self) {
        while let Ok((id, outcome)) = self.result_rx.try_recv() {
            self.testing.remove(&id);
            let name = self.server(&id).map(|s| s.name.clone()).unwrap_or_default();
            match outcome {
                Ok(()) => {
                    if let Some(s) = self.config.servers.iter_mut().find(|s| s.id == id) {
                        s.connected = true;
                    }
                    self.save();
                    self.set_status(format!("Connected to {name}."), false);
                    self.selected = Some(id.clone());
                    if self.setup_id.as_deref() == Some(&id) {
                        self.setup_id = None;
                    }
                }
                Err(e) => self.set_status(format!("Connection to {name} failed: {e}"), true),
            }
        }
    }

    fn create_server(&mut self, form: &AddForm) -> Result<String, String> {
        let name = form.name.trim();
        let host = form.host.trim();
        let user = form.user.trim();
        if name.is_empty() {
            return Err("Name is required".into());
        }
        if self.config.servers.iter().any(|s| s.name == name) {
            return Err(format!("A server named '{name}' already exists"));
        }
        ssh::validate_destination(host, user)?;
        let port: u16 = if form.port.trim().is_empty() {
            22
        } else {
            form.port.trim().parse().map_err(|_| "Port must be a number 1-65535")?
        };
        if port == 0 {
            return Err("Port must be a number 1-65535".into());
        }

        let id = unique_id();
        ssh::generate_key(&id)?;
        self.config.servers.push(Server {
            id: id.clone(),
            name: name.to_string(),
            host: host.to_string(),
            port,
            user: user.to_string(),
            connected: false,
        });
        self.save();
        Ok(id)
    }

    fn remove_server(&mut self, id: &str) {
        let name = self.server(id).map(|s| s.name.clone()).unwrap_or_default();
        self.config.servers.retain(|s| s.id != id);
        self.trees.remove(id);
        if self.selected.as_deref() == Some(id) {
            self.selected = None;
        }
        if self.setup_id.as_deref() == Some(id) {
            self.setup_id = None;
        }
        self.save();
        match ssh::remove_key(id) {
            Ok(()) => self.set_status(format!("Deleted {name}."), false),
            Err(e) => self.set_status(format!("Deleted {name}, but: {e}"), true),
        }
    }

    /// Load the top-level mount list for `server` if it has not been loaded.
    fn ensure_tree(&mut self, server: &Server) {
        if self.trees.contains_key(&server.id) {
            return;
        }
        self.spawn_mounts(server);
    }

    fn spawn_mounts(&mut self, server: &Server) {
        self.trees.insert(
            server.id.clone(),
            Tree {
                loading: true,
                ..Default::default()
            },
        );
        let tx = self.listing_tx.clone();
        let server = server.clone();
        thread::spawn(move || {
            let result = browse::list_mounts(&server);
            let _ = tx.send((server.id.clone(), Listing::Mounts(result)));
        });
    }

    /// List the children of `path`, from the directory index when it covers the
    /// path and the host has been scanned, otherwise by querying the host.
    fn spawn_children(&self, server: &Server, path: String, mount: Option<String>) {
        let tx = self.listing_tx.clone();
        let server = server.clone();
        let db_url = self.db_url.clone();
        thread::spawn(move || {
            if let (Some(url), Some(mount)) = (db_url, mount)
                && browse::use_index(&mount, &path)
                && let Some((paths, scanned_at)) = read_index(&url, &server.id, &mount, &path)
            {
                let result = Ok(paths);
                let _ = tx.send((
                    server.id.clone(),
                    Listing::Children { path, result, indexed_at: Some(scanned_at) },
                ));
                return;
            }
            let result = browse::list_children(&server, &path);
            let _ = tx.send((
                server.id.clone(),
                Listing::Children { path, result, indexed_at: None },
            ));
        });
    }

    /// Apply finished directory listings to the trees.
    fn poll_listings(&mut self) {
        while let Ok((id, listing)) = self.listing_rx.try_recv() {
            let Some(tree) = self.trees.get_mut(&id) else {
                continue; // server was deleted while listing
            };
            match listing {
                Listing::Mounts(result) => {
                    tree.loading = false;
                    match result {
                        Ok(paths) => {
                            tree.nodes = browse::nodes_from_paths(paths, false);
                            tree.error = None;
                        }
                        Err(e) => tree.error = Some(e),
                    }
                }
                Listing::Children { path, result, indexed_at } => {
                    if indexed_at.is_some() {
                        tree.indexed_at = indexed_at;
                    }
                    if let Some(node) = browse::find_mut(&mut tree.nodes, &path) {
                        node.loading = false;
                        match result {
                            Ok(paths) => {
                                node.children = Some(browse::nodes_from_paths(paths, true));
                                node.error = None;
                            }
                            Err(e) => node.error = Some(e),
                        }
                    }
                }
            }
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("menu_bar").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("Servers", |ui| {
                    let connected: Vec<(String, String)> = self
                        .config
                        .servers
                        .iter()
                        .filter(|s| s.connected)
                        .map(|s| (s.id.clone(), s.name.clone()))
                        .collect();

                    if connected.is_empty() {
                        ui.add_enabled(false, egui::Button::new("No connected servers"));
                    }
                    for (id, name) in connected {
                        let is_selected = self.selected.as_deref() == Some(&id);
                        if ui.selectable_label(is_selected, name).clicked() {
                            self.selected = Some(id);
                            ui.close();
                        }
                    }

                    let pending: Vec<(String, String)> = self
                        .config
                        .servers
                        .iter()
                        .filter(|s| !s.connected)
                        .map(|s| (s.id.clone(), s.name.clone()))
                        .collect();
                    if !pending.is_empty() {
                        ui.separator();
                        ui.menu_button("Pending Setup", |ui| {
                            for (id, name) in &pending {
                                if ui.button(name).clicked() {
                                    self.setup_id = Some(id.clone());
                                    ui.close();
                                }
                            }
                        });
                    }

                    ui.separator();
                    if ui.button("Add Server...").clicked() {
                        self.add_form = Some(AddForm {
                            port: "22".into(),
                            ..Default::default()
                        });
                        ui.close();
                    }
                    ui.menu_button("Delete Server", |ui| {
                        if self.config.servers.is_empty() {
                            ui.add_enabled(false, egui::Button::new("No servers"));
                        }
                        for s in &self.config.servers {
                            if ui.button(&s.name).clicked() {
                                self.delete_id = Some(s.id.clone());
                                ui.close();
                            }
                        }
                    });
                });
            });
        });
    }

    fn add_window(&mut self, ctx: &egui::Context) {
        let Some(mut form) = self.add_form.take() else {
            return;
        };
        let mut open = true;
        let mut create = false;
        let mut cancel = false;

        egui::Window::new("Add Server")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                egui::Grid::new("add_server_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("Name");
                        ui.text_edit_singleline(&mut form.name);
                        ui.end_row();
                        ui.label("Host");
                        ui.text_edit_singleline(&mut form.host);
                        ui.end_row();
                        ui.label("User");
                        ui.text_edit_singleline(&mut form.user);
                        ui.end_row();
                        ui.label("Port");
                        ui.text_edit_singleline(&mut form.port);
                        ui.end_row();
                    });
                ui.add_space(6.0);
                ui.label(
                    "Creating the server generates an SSH key. You will copy its public \
                     key onto the server next.",
                );
                if let Some(err) = &form.error {
                    ui.colored_label(egui::Color32::RED, err);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Create").clicked() {
                        create = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });

        if create {
            match self.create_server(&form) {
                Ok(id) => {
                    self.set_status("Server added. Install its public key, then test the connection.", false);
                    self.setup_id = Some(id);
                    return; // dialog closes
                }
                Err(e) => form.error = Some(e),
            }
        }
        if cancel || !open {
            return;
        }
        self.add_form = Some(form);
    }

    fn setup_window(&mut self, ctx: &egui::Context) {
        let Some(id) = self.setup_id.clone() else {
            return;
        };
        let Some(server) = self.server(&id).cloned() else {
            self.setup_id = None;
            return;
        };
        let public_key = ssh::read_public_key(&id).unwrap_or_else(|e| format!("(unavailable: {e})"));
        let testing = self.testing.contains(&id);
        let mut close = false;
        let mut test = false;

        egui::Window::new(format!("Finish setup: {}", server.name))
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.label(format!("Target: {}@{}:{}", server.user, server.host, server.port));
                ui.add_space(4.0);
                ui.label("1. Add this public key to the server's authorized_keys for that user:");
                ui.label("   ~/.ssh/authorized_keys  (Linux)");
                ui.add_space(4.0);
                let mut key_text = public_key.clone();
                ui.add(
                    egui::TextEdit::multiline(&mut key_text)
                        .desired_width(f32::INFINITY)
                        .desired_rows(3)
                        .font(egui::TextStyle::Monospace),
                );
                ui.horizontal(|ui| {
                    if ui.button("Copy public key").clicked() {
                        ui.ctx().copy_text(public_key.clone());
                    }
                });
                ui.add_space(6.0);
                ui.label("2. Test the connection:");
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!testing, |ui| {
                        if ui.button("Test connection").clicked() {
                            test = true;
                        }
                    });
                    if testing {
                        ui.spinner();
                        ui.label("Connecting...");
                    }
                });
                ui.add_space(6.0);
                if ui.button("Close").clicked() {
                    close = true;
                }
            });

        if test {
            self.start_test(&id);
        }
        if close {
            self.setup_id = None;
        }
    }

    fn delete_window(&mut self, ctx: &egui::Context) {
        let Some(id) = self.delete_id.clone() else {
            return;
        };
        let Some(server) = self.server(&id).cloned() else {
            self.delete_id = None;
            return;
        };
        let mut confirm = false;
        let mut cancel = false;

        egui::Window::new("Delete Server")
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(format!("Delete '{}' ({}@{})?", server.name, server.user, server.host));
                ui.label("This removes the server entry and its generated private key.");
                ui.label("The public key stays in the server's authorized_keys; remove it there by hand.");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Delete").clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });

        if confirm {
            self.remove_server(&id);
            self.delete_id = None;
        } else if cancel {
            self.delete_id = None;
        }
    }

    fn central(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            let connected: Vec<(String, String)> = self
                .config
                .servers
                .iter()
                .filter(|s| s.connected)
                .map(|s| (s.id.clone(), s.host.clone()))
                .collect();

            if connected.is_empty() {
                ui.heading("laits-backup");
                ui.label("No connected servers yet. Use Servers > Add Server... to add one.");
                return;
            }

            ui.horizontal_wrapped(|ui| {
                for (id, host) in &connected {
                    let selected = self.selected.as_deref() == Some(id.as_str());
                    if computer_tile(ui, host, selected).clicked() {
                        self.selected = Some(id.clone());
                    }
                }
            });
            ui.separator();

            let Some(id) = self.selected.clone() else {
                ui.label("Select a computer to see its details.");
                return;
            };
            let Some(server) = self.server(&id).cloned() else {
                self.selected = None;
                return;
            };
            ui.heading(&server.name);
            ui.horizontal(|ui| {
                ui.label(format!("{}@{}:{}", server.user, server.host, server.port));
                let testing = self.testing.contains(&id);
                ui.add_enabled_ui(!testing, |ui| {
                    if ui.button("Re-test connection").clicked() {
                        self.start_test(&id);
                    }
                });
                if testing {
                    ui.spinner();
                }
            });
            ui.separator();

            ui.heading("Directories to back up");
            ui.label("Check a directory to select it and everything beneath it. Uncheck anything you don't want backed up.");
            self.ensure_tree(&server);

            let mut requests: Vec<String> = Vec::new();
            let mut retry = false;
            if let Some(tree) = self.trees.get_mut(&id) {
                if tree.loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Listing mount points...");
                    });
                } else if let Some(err) = &tree.error {
                    ui.colored_label(egui::Color32::RED, format!("Could not list directories: {err}"));
                    if ui.button("Retry").clicked() {
                        retry = true;
                    }
                } else {
                    let selected = browse::selected_paths(&tree.nodes).len();
                    ui.label(format!("{selected} directories selected"));
                    if let Some(scanned_at) = tree.indexed_at {
                        let age = now_secs() - scanned_at;
                        ui.label(format!("Directory index updated {}", browse::describe_age(age)));
                    }
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            draw_tree(ui, &mut tree.nodes, 0, &mut requests);
                        });
                }
            }

            for path in requests {
                let mount = self.trees.get(&id).and_then(|t| browse::mount_for(&t.nodes, &path));
                self.spawn_children(&server, path, mount);
            }
            if retry {
                self.trees.remove(&id);
            }
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        if let Some((msg, is_error)) = self.status.clone() {
            egui::Panel::bottom("status").show(ui, |ui| {
                let color = if is_error { egui::Color32::RED } else { ui.visuals().text_color() };
                ui.horizontal(|ui| {
                    ui.colored_label(color, msg);
                    if ui.small_button("x").clicked() {
                        self.status = None;
                    }
                });
            });
        }
    }
}

impl eframe::App for BackupApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_tests();
        self.poll_listings();
        let listing_busy = self
            .trees
            .values()
            .any(|t| t.loading || browse::any_loading(&t.nodes));
        if !self.testing.is_empty() || listing_busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }

        self.menu_bar(ui);
        self.status_bar(ui);
        self.central(ui);
        self.add_window(&ctx);
        self.setup_window(&ctx);
        self.delete_window(&ctx);
    }
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Children of `path` and the scan time, from the directory index. `None` when
/// the index is unreachable, the mount has not been indexed yet, or the host
/// has never been scanned successfully.
fn read_index(url: &str, server_id: &str, mount: &str, path: &str) -> Option<(Vec<String>, i64)> {
    let mut store = Store::connect(url).ok()?;
    if !store.mount_indexed(server_id, mount).ok()? {
        return None;
    }
    let scanned_at = store.last_scan_ok(server_id).ok()??;
    let kids = store.children(server_id, path).ok()?;
    Some((kids, scanned_at))
}

/// Nanosecond timestamp in hex: unique enough for one user's server list.
fn unique_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("srv-{nanos:x}")
}
