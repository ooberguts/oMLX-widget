//! The window. Everything that touches the network or the disk runs on another
//! thread and reports back over a channel.

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke};
use omlx_client::client::{self, Model, Problem, ProblemKind};
use omlx_client::discover::{self, Host};
use omlx_client::hermes::{self, Profile, Target};
use omlx_client::pairing::Pairing;
use omlx_client::store::{secret, Settings};
use omlx_client::{update, wsl, VERSION};

use crate::updater::{lock, Command, Status, Updater, FILE_WRITES};

const BG: Color32 = Color32::from_rgb(0x11, 0x13, 0x1a);
const CARD: Color32 = Color32::from_rgb(0x19, 0x1c, 0x25);
const CARD2: Color32 = Color32::from_rgb(0x1f, 0x23, 0x30);
const LINE: Color32 = Color32::from_rgb(0x2a, 0x2f, 0x3d);
const TEXT: Color32 = Color32::from_rgb(0xe8, 0xec, 0xf5);
const DIM: Color32 = Color32::from_rgb(0x8b, 0x93, 0xa7);
const OK: Color32 = Color32::from_rgb(0x3d, 0xdc, 0x91);
const WARN: Color32 = Color32::from_rgb(0xff, 0xb5, 0x45);
const CRIT: Color32 = Color32::from_rgb(0xff, 0x5f, 0x6d);
const ACCENT: Color32 = Color32::from_rgb(0x5b, 0x9d, 0xff);

const POLL: Duration = Duration::from_secs(6);
const CONFIRM: Duration = Duration::from_secs(5);

enum Msg {
    Paired(u64, Pairing, Result<Vec<Model>, Problem>),
    Models(u64, Result<Vec<Model>, Problem>),
    Tested(u64, String, Result<(), String>),
    Profiles(Vec<Profile>),
    Applied(u64, Result<hermes::Applied, String>),
    Wsl(u64, Vec<wsl::Install>, Option<IpAddr>),
    Hosts(Vec<Host>),
    HostsDone(Result<(), String>),
}

#[derive(Clone)]
enum Remote {
    Connecting,
    Connected,
    Trouble(Problem),
}

/// A line of feedback under a control.
#[derive(Default)]
struct Note(Option<(Color32, String)>);

impl Note {
    fn set(&mut self, color: Color32, text: impl Into<String>) {
        self.0 = Some((color, text.into()));
    }
    fn clear(&mut self) {
        self.0 = None;
    }
    fn show(&self, ui: &mut egui::Ui) {
        if let Some((color, text)) = &self.0 {
            ui.add(egui::Label::new(RichText::new(text).color(*color)).wrap());
        }
    }
}

pub struct App {
    ctx: egui::Context,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    settings: Arc<Mutex<Settings>>,
    updater: Updater,
    started_marker: Option<PathBuf>,
    frames: u32,
    focused: bool,

    pairing: Option<Pairing>,
    /// Drops answers meant for an earlier pairing.
    generation: u64,
    remote: Remote,
    models: Vec<Model>,
    model: String,
    polling: bool,
    last_poll: Option<Instant>,

    code: String,
    connecting: bool,
    pair_note: Note,
    hosts: Vec<Host>,
    finding: bool,
    find_note: Note,

    testing: Option<Instant>,
    test_note: Note,

    hermes_root: Option<PathBuf>,
    profiles: Option<Vec<Profile>>,
    profile: Option<PathBuf>,
    confirm_default: Option<Instant>,
    applying: bool,
    apply_note: Note,
    wsl: Vec<wsl::Install>,
    host_ip: Option<IpAddr>,

    confirm_forget: Option<Instant>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, started_marker: Option<PathBuf>) -> App {
        style(&cc.egui_ctx);
        let (tx, rx) = channel();
        let settings = Arc::new(Mutex::new(Settings::load()));
        let updater = Updater::start(cc.egui_ctx.clone(), settings.clone());
        let origin = lock(&settings).origin.clone();
        let mut app = App {
            ctx: cc.egui_ctx.clone(),
            tx,
            rx,
            settings,
            updater,
            started_marker,
            frames: 0,
            focused: true,
            pairing: None,
            generation: 0,
            remote: Remote::Connecting,
            models: Vec::new(),
            model: String::new(),
            polling: false,
            last_poll: None,
            code: String::new(),
            connecting: false,
            pair_note: Note::default(),
            hosts: Vec::new(),
            finding: false,
            find_note: Note::default(),
            testing: None,
            test_note: Note::default(),
            hermes_root: hermes::root(),
            profiles: None,
            profile: None,
            confirm_default: None,
            applying: false,
            apply_note: Note::default(),
            wsl: Vec::new(),
            host_ip: None,
            confirm_forget: None,
        };
        if let Some(origin) = origin {
            match secret::load(secret::TARGET).and_then(|k| Pairing::from_saved(&origin, &k)) {
                Some(p) => app.connected_to(p),
                None => app.pair_note.set(
                    WARN,
                    "The saved key could not be read from Windows Credential Manager. Paste a pairing code again.",
                ),
            }
        }
        #[cfg(debug_assertions)]
        if let Ok(code) = std::env::var("OMLX_DEV_PAIR") {
            app.code = code;
            app.pair();
        }
        app
    }

    fn spawn(&self, work: impl FnOnce() -> Msg + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
    }

    /// Start using `p`: forget what was known of any other host.
    fn connected_to(&mut self, p: Pairing) {
        self.generation += 1;
        self.pairing = Some(p);
        self.remote = Remote::Connecting;
        self.models.clear();
        self.model.clear();
        self.polling = false;
        self.last_poll = None;
        self.testing = None;
        self.test_note.clear();
        self.applying = false;
        self.apply_note.clear();
        self.host_ip = None;
        self.refresh_hermes();
    }

    fn pair(&mut self) {
        let Some(p) = Pairing::parse(&self.code) else {
            self.pair_note.set(
                CRIT,
                "That isn't a pairing code. It starts with omlx:// (use Copy pairing code on the host).",
            );
            return;
        };
        self.connecting = true;
        self.generation += 1;
        self.polling = false;
        self.pair_note
            .set(DIM, format!("Connecting to {}...", p.host));
        let generation = self.generation;
        self.spawn(move || {
            let result = client::models(&p);
            Msg::Paired(generation, p, result)
        });
    }

    /// A rejected key is not saved; an unreachable host is, to retry later.
    fn paired(&mut self, p: Pairing, result: Result<Vec<Model>, Problem>) {
        self.connecting = false;
        if let Err(problem) = &result {
            if problem.kind == ProblemKind::Rejected {
                self.pair_note.set(CRIT, problem.detail.clone());
                return;
            }
        }
        let saved = {
            let _writes = lock(&FILE_WRITES);
            secret::save(secret::TARGET, &p.key).and_then(|_| {
                let mut s = lock(&self.settings);
                s.origin = Some(p.origin());
                s.save()
            })
        };
        let host = p.host.clone();
        self.code.clear();
        self.connected_to(p);
        let note = match &saved {
            Ok(()) => String::new(),
            Err(e) => {
                format!(" The pairing could not be saved, so paste the code again next time: {e}")
            }
        };
        match result {
            Ok(models) => {
                self.pair_note.set(
                    if saved.is_ok() { OK } else { WARN },
                    format!("Paired with {host}.{note}"),
                );
                self.got_models(Ok(models));
            }
            Err(problem) => {
                self.pair_note
                    .set(WARN, format!("Saved. {}{note}", problem.detail));
                self.got_models(Err(problem));
            }
        }
    }

    fn poll(&mut self) {
        let Some(p) = self.pairing.clone() else {
            return;
        };
        if self.polling || self.connecting {
            return;
        }
        self.polling = true;
        self.last_poll = Some(Instant::now());
        let generation = self.generation;
        self.spawn(move || Msg::Models(generation, client::models(&p)));
    }

    fn got_models(&mut self, result: Result<Vec<Model>, Problem>) {
        self.polling = false;
        self.last_poll = Some(Instant::now());
        match result {
            Ok(models) => {
                self.models = models;
                if !self.models.iter().any(|m| m.id == self.model) {
                    let pick = self
                        .models
                        .iter()
                        .find(|m| m.target.is_some())
                        .or_else(|| self.models.iter().find(|m| m.loaded))
                        .or(self.models.first());
                    self.model = pick.map(|m| m.id.clone()).unwrap_or_default();
                }
                self.remote = Remote::Connected;
            }
            Err(problem) => {
                // old good news no longer applies
                if matches!(self.remote, Remote::Connected) {
                    self.pair_note.clear();
                    self.test_note.clear();
                }
                if problem.kind == ProblemKind::Rejected {
                    self.models.clear();
                    self.model.clear();
                }
                self.remote = Remote::Trouble(problem);
            }
        }
    }

    /// Profiles on this PC, and Hermes installs in WSL.
    fn refresh_hermes(&mut self) {
        self.refresh_profiles();
        let Some(p) = self.pairing.clone() else {
            return;
        };
        let generation = self.generation;
        self.spawn(move || {
            let installs = wsl::find();
            Msg::Wsl(generation, installs, client::host_ipv4(&p))
        });
    }

    fn refresh_profiles(&mut self) {
        let root = self.hermes_root.clone();
        self.spawn(move || Msg::Profiles(root.map(|r| hermes::discover(&r)).unwrap_or_default()));
    }

    fn find_hosts(&mut self) {
        self.finding = true;
        self.hosts.clear();
        self.find_note
            .set(DIM, "Looking for hosts on your network...");
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        self.spawn(move || {
            Msg::HostsDone(discover::find(Duration::from_secs(8), |hosts| {
                let _ = tx.send(Msg::Hosts(hosts));
                ctx.request_repaint();
            }))
        });
    }

    fn receive(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Paired(g, p, result) if g == self.generation => self.paired(p, result),
                Msg::Models(g, result) if g == self.generation => self.got_models(result),
                Msg::Tested(g, model, result) if g == self.generation => {
                    self.testing = None;
                    match result {
                        Ok(()) => self.test_note.set(OK, format!("{model} answered.")),
                        Err(e) => self.test_note.set(CRIT, e),
                    }
                }
                Msg::Profiles(found) => {
                    if !found.iter().any(|p| Some(&p.home) == self.profile.as_ref()) {
                        let host = self.pairing.as_ref().map(|p| p.host.as_str()).unwrap_or("");
                        self.profile = found
                            .get(hermes::preferred(&found, host))
                            .map(|p| p.home.clone());
                    }
                    self.profiles = Some(found);
                }
                Msg::Applied(g, result) => {
                    self.applying = false;
                    if g == self.generation {
                        match result {
                            Ok(done) => {
                                let backup = done
                                    .backup
                                    .and_then(|b| {
                                        b.file_name().map(|n| n.to_string_lossy().into_owned())
                                    })
                                    .map(|n| format!(" The old config is saved as {n}."))
                                    .unwrap_or_default();
                                match done.warning {
                                    Some(w) => self
                                        .apply_note
                                        .set(WARN, format!("Configured. {w}{backup}")),
                                    None => self.apply_note.set(
                                        OK,
                                        format!("Configured. Restart Hermes to use it.{backup}"),
                                    ),
                                }
                            }
                            Err(e) => self.apply_note.set(CRIT, format!("Failed: {e}")),
                        }
                        self.refresh_profiles();
                    }
                }
                Msg::Wsl(g, installs, ip) if g == self.generation => {
                    self.wsl = installs;
                    self.host_ip = ip;
                }
                Msg::Hosts(hosts) => {
                    self.hosts = hosts;
                    self.find_note.clear();
                }
                Msg::HostsDone(result) => {
                    self.finding = false;
                    match result {
                        Err(e) => self.find_note.set(CRIT, format!("Could not search the network: {e}")),
                        Ok(()) if self.hosts.is_empty() => self.find_note.set(
                            WARN,
                            "No hosts found. Check that sharing is on and Windows Firewall allows this app on private networks. The pairing code works either way.",
                        ),
                        Ok(()) => self.find_note.clear(),
                    }
                }
                _ => {} // answers for an earlier pairing
            }
        }
    }

    // ── screens ──

    fn header(&self, ui: &mut egui::Ui) {
        let (color, state) = match (&self.pairing, &self.remote) {
            (None, _) => (DIM, "not paired"),
            (_, Remote::Connecting) => (WARN, "connecting"),
            (_, Remote::Connected) => (OK, "connected"),
            (_, Remote::Trouble(p)) => match p.kind {
                ProblemKind::Unreachable => (CRIT, "unreachable"),
                ProblemKind::Rejected => (CRIT, "key rejected"),
                ProblemKind::Error => (WARN, "problem"),
            },
        };
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 18.0), egui::Sense::hover());
            ui.painter().circle_filled(rect.center(), 4.5, color);
            ui.label(RichText::new("oMLX").strong().size(17.0));
            ui.label(RichText::new(state).color(color));
        });
    }

    fn pairing_form(&mut self, ui: &mut egui::Ui) {
        hint(ui, "On the Mac that runs the models: Network tab, turn sharing on, then Copy pairing code.");
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.code)
                .password(true)
                .hint_text("omlx://...  pairing code")
                .desired_width(f32::INFINITY),
        );
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.horizontal(|ui| {
            let ready = !self.connecting && !self.code.trim().is_empty();
            if ui.add_enabled(ready, primary("Connect")).clicked() || (enter && ready) {
                self.pair();
            }
            if self.connecting {
                ui.spinner();
            }
        });
        self.pair_note.show(ui);
    }

    fn pairing_screen(&mut self, ui: &mut egui::Ui) {
        card(ui, "Pair with a host", |ui| self.pairing_form(ui));
        card(ui, "Hosts on your network", |ui| {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.finding, egui::Button::new("Find hosts"))
                    .clicked()
                {
                    self.find_hosts();
                }
                if self.finding {
                    ui.spinner();
                }
            });
            for h in &self.hosts {
                ui.horizontal_wrapped(|ui| {
                    ui.label(&h.name);
                    ui.label(RichText::new(&h.address).color(DIM));
                });
            }
            self.find_note.show(ui);
            hint(
                ui,
                "Finding a host does not pair with it: you still need its pairing code.",
            );
        });
    }

    fn connected_screen(&mut self, ui: &mut egui::Ui) {
        let Some(p) = self.pairing.clone() else {
            return;
        };
        let connected = matches!(self.remote, Remote::Connected);
        let rejected =
            matches!(&self.remote, Remote::Trouble(t) if t.kind == ProblemKind::Rejected);

        card(ui, "Host", |ui| {
            ui.label(RichText::new(&p.host).strong().size(16.0));
            match &self.remote {
                Remote::Connecting => hint(ui, "Connecting..."),
                Remote::Connected => {
                    let real: Vec<&Model> =
                        self.models.iter().filter(|m| m.target.is_none()).collect();
                    let loaded: Vec<&str> = real
                        .iter()
                        .filter(|m| m.loaded)
                        .map(|m| m.id.as_str())
                        .collect();
                    let s = if real.len() == 1 { "" } else { "s" };
                    hint(ui, &format!("Port {} · {} model{s}", p.port, real.len()));
                    if loaded.is_empty() {
                        hint(ui, "Nothing loaded right now.");
                    } else {
                        hint(ui, &format!("Loaded: {}", loaded.join(", ")));
                    }
                }
                Remote::Trouble(t) => {
                    let color = if t.kind == ProblemKind::Error {
                        WARN
                    } else {
                        CRIT
                    };
                    ui.add(egui::Label::new(RichText::new(&t.detail).color(color)).wrap());
                    if ui
                        .add_enabled(!self.polling, egui::Button::new("Retry"))
                        .clicked()
                    {
                        self.remote = Remote::Connecting;
                        self.poll();
                    }
                }
            }
            // the outcome of the pairing just made
            if connected {
                self.pair_note.show(ui);
            }
        });

        if rejected {
            card(ui, "Pair again", |ui| self.pairing_form(ui));
        }

        card(ui, "Model", |ui| {
            let label = |m: &Model| match &m.target {
                Some(t) => format!("{} ({t})", m.id),
                None if m.loaded => format!("{}  •", m.id),
                None => m.id.clone(),
            };
            let selected = self.models.iter().find(|m| m.id == self.model);
            let text = selected
                .map(label)
                .unwrap_or_else(|| "no models available".into());
            let context = selected.map(|m| m.context).unwrap_or(0);
            let before = self.model.clone();
            egui::ComboBox::from_id_salt("model")
                .width(ui.available_width())
                .truncate()
                .selected_text(text)
                .show_ui(ui, |ui| {
                    for m in &self.models {
                        ui.selectable_value(&mut self.model, m.id.clone(), label(m));
                    }
                });
            if before != self.model {
                self.test_note.clear();
                self.apply_note.clear();
            }
            hint(
                ui,
                &if context > 0 {
                    format!("Context window: {context} tokens")
                } else {
                    "Context window: not reported by the host".into()
                },
            );
            ui.horizontal(|ui| {
                let ready = connected && !self.model.is_empty() && self.testing.is_none();
                if ui.add_enabled(ready, egui::Button::new("Test")).clicked() {
                    self.testing = Some(Instant::now());
                    self.test_note.clear();
                    let (p, model, g) = (p.clone(), self.model.clone(), self.generation);
                    self.spawn(move || {
                        let result = client::chat_test(&p, &model);
                        Msg::Tested(g, model, result)
                    });
                }
                if let Some(since) = self.testing {
                    ui.spinner();
                    ui.label(RichText::new(format!("{}s", since.elapsed().as_secs())).color(DIM));
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                }
            });
            if self.testing.is_some() {
                hint(
                    ui,
                    "A first request loads the model, which can take a few minutes.",
                );
            }
            self.test_note.show(ui);
        });

        card(ui, "Hermes", |ui| self.hermes_card(ui, &p, connected));

        if !self.wsl.is_empty() || self.profiles.as_ref().is_some_and(Vec::is_empty) {
            card(ui, "Hermes in WSL or elsewhere", |ui| self.wsl_card(ui, &p));
        }

        ui.horizontal(|ui| {
            let armed = self.confirm_forget.is_some_and(|t| t.elapsed() < CONFIRM);
            let text = if armed {
                "Click again to forget"
            } else {
                "Forget host"
            };
            let button =
                egui::Button::new(RichText::new(text).color(if armed { CRIT } else { TEXT }));
            if ui.add(button).clicked() {
                if armed {
                    self.forget();
                } else {
                    self.confirm_forget = Some(Instant::now());
                    ui.ctx().request_repaint_after(CONFIRM);
                }
            }
        });
    }

    fn hermes_card(&mut self, ui: &mut egui::Ui, p: &Pairing, connected: bool) {
        let Some(profiles) = self.profiles.clone() else {
            hint(ui, "Looking for profiles...");
            return;
        };
        let describe = |p: &Profile| match (p.wired, &p.provider) {
            (true, _) => format!("{} · oMLX", p.name),
            (false, Some(other)) => format!("{} · {other}", p.name),
            (false, None) => format!("{} · not configured", p.name),
        };
        let selected = profiles
            .iter()
            .find(|x| Some(&x.home) == self.profile.as_ref());
        if profiles.is_empty() {
            let place = self.hermes_root.as_ref().map(|r| r.display().to_string());
            hint(ui, &format!(
                "No Hermes profiles found in {}. Install Hermes Agent and run it once, or set HERMES_HOME, then Refresh.",
                place.as_deref().unwrap_or("this user's folder")
            ));
        } else {
            let before = self.profile.clone();
            egui::ComboBox::from_id_salt("profile")
                .width(ui.available_width())
                .truncate()
                .selected_text(selected.map(describe).unwrap_or_default())
                .show_ui(ui, |ui| {
                    for x in &profiles {
                        ui.selectable_value(&mut self.profile, Some(x.home.clone()), describe(x));
                    }
                });
            if before != self.profile {
                self.confirm_default = None;
                self.apply_note.clear();
            }
        }
        if let Some(x) = selected {
            if let Some(m) = &x.model {
                hint(ui, &format!("Currently: {m}"));
            }
            hint(ui, &x.home.display().to_string());
        }
        ui.horizontal(|ui| {
            // Rewriting the primary profile is worth a second look.
            let armed = self.confirm_default.is_some_and(|t| t.elapsed() < CONFIRM);
            let text = if armed {
                "Overwrite default profile?"
            } else {
                "Use as Hermes model"
            };
            let ready = connected && !self.model.is_empty() && selected.is_some() && !self.applying;
            let button = if armed {
                egui::Button::new(RichText::new(text).color(CRIT))
            } else {
                primary(text)
            };
            if ui.add_enabled(ready, button).clicked() {
                if let Some(x) = selected {
                    if x.name == "default" && !armed {
                        self.confirm_default = Some(Instant::now());
                        ui.ctx().request_repaint_after(CONFIRM);
                    } else {
                        self.apply(p, x.home.clone());
                    }
                }
            }
            if ui.button("Refresh").clicked() {
                self.refresh_hermes();
            }
        });
        self.apply_note.show(ui);
    }

    fn selected_context(&self) -> u64 {
        self.models
            .iter()
            .find(|m| m.id == self.model)
            .map(|m| m.context)
            .unwrap_or(0)
    }

    fn apply(&mut self, p: &Pairing, home: PathBuf) {
        self.confirm_default = None;
        self.applying = true;
        self.apply_note.set(DIM, "Writing the profile...");
        let (model, context, g) = (self.model.clone(), self.selected_context(), self.generation);
        let (origin, key) = (p.origin(), p.key.clone());
        self.spawn(move || {
            let _writes = lock(&FILE_WRITES);
            let base_url = format!("{origin}/v1");
            let target = Target {
                model: &model,
                base_url: &base_url,
                api_key: &key,
                context,
            };
            Msg::Applied(g, hermes::apply(&home, target))
        });
    }

    fn wsl_card(&mut self, ui: &mut egui::Ui, p: &Pairing) {
        for install in &self.wsl {
            ui.label(format!("{}: {}", install.distro, install.home));
        }
        hint(ui, "This app does not edit a Hermes outside Windows. Merge this into its config.yaml, and delete any old base_url, api_key and api_mode lines in its model section.");
        // WSL cannot resolve .local names, so offer the address
        let host = self
            .host_ip
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| p.host.clone());
        let base_url = format!("http://{host}:{}/v1", p.port);
        let model = if self.model.is_empty() {
            "local"
        } else {
            &self.model
        };
        let target = |key| Target {
            model,
            base_url: &base_url,
            api_key: key,
            context: self.selected_context(),
        };
        egui::Frame::new()
            .fill(BG)
            .corner_radius(CornerRadius::same(6))
            .inner_margin(8)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(
                    egui::Label::new(
                        RichText::new(hermes::config_block(target("YOUR-KEY")).trim_end())
                            .monospace()
                            .size(12.0),
                    )
                    .wrap(),
                );
            });
        if ui.button("Copy config (includes the key)").clicked() {
            ui.ctx().copy_text(hermes::config_block(target(&p.key)));
        }
        if self.host_ip.is_some() {
            hint(ui, "It uses the host's current IP address, because WSL cannot look up .local names. Copy it again if the address changes.");
        }
    }

    fn forget(&mut self) {
        self.confirm_forget = None;
        let result = {
            let _writes = lock(&FILE_WRITES);
            secret::delete(secret::TARGET).and_then(|_| {
                let mut s = lock(&self.settings);
                s.origin = None;
                s.save()
            })
        };
        self.generation += 1;
        self.pairing = None;
        self.models.clear();
        self.model.clear();
        self.wsl.clear();
        self.profiles = None;
        self.profile = None;
        self.polling = false;
        self.testing = None;
        self.applying = false;
        match result {
            Ok(()) => self
                .pair_note
                .set(DIM, "Host forgotten. Hermes profiles keep their settings."),
            Err(e) => self.pair_note.set(CRIT, e),
        }
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        card(ui, "Updates", |ui| {
            let status = lock(&self.updater.status).clone();
            let mut offer = None;
            match &status {
                Status::Checking => hint(ui, &format!("Version {VERSION}. Checking...")),
                Status::UpToDate => hint(ui, &format!("Version {VERSION} is up to date.")),
                Status::Available(r) => {
                    ui.label(
                        RichText::new(format!("Version {VERSION}. {} is available.", r.version))
                            .color(ACCENT),
                    );
                    offer = Some(r.clone());
                }
                Status::Installing(v) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Installing {v}..."));
                    });
                }
                Status::Failed(e, r) => {
                    hint(ui, &format!("Version {VERSION}."));
                    ui.add(egui::Label::new(RichText::new(e).color(WARN)).wrap());
                    offer = r.clone();
                }
            }
            ui.horizontal_wrapped(|ui| {
                let busy = matches!(status, Status::Checking | Status::Installing(_));
                if let Some(r) = offer {
                    let button = primary(&format!("Update to {}", r.version));
                    if ui
                        .add_enabled(cfg!(windows) && !self.applying, button)
                        .clicked()
                    {
                        let _ = self.updater.commands.send(Command::Install);
                    }
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Check now"))
                    .clicked()
                {
                    let _ = self.updater.commands.send(Command::Check);
                }
            });
            let mut auto = lock(&self.settings).auto_update;
            if ui
                .checkbox(&mut auto, "Install updates automatically")
                .changed()
            {
                let mut s = lock(&self.settings);
                s.auto_update = auto;
                if let Err(e) = s.save() {
                    self.pair_note.set(WARN, e);
                }
                drop(s);
                let _ = self.updater.commands.send(Command::AutoChanged);
            }
        });
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.receive();
        let rejected =
            matches!(&self.remote, Remote::Trouble(p) if p.kind == ProblemKind::Rejected);
        // a rejected key is not retried until the user acts
        if self.pairing.is_some() && !rejected {
            if self.last_poll.is_none_or(|t| t.elapsed() >= POLL) {
                self.poll();
            }
            ctx.request_repaint_after(POLL);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // a profile added while the window was in the background shows up on return
        let focused = ui.input(|i| i.viewport().focused.unwrap_or(true));
        if focused && !self.focused && self.pairing.is_some() {
            self.refresh_profiles();
        }
        self.focused = focused;

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(12))
            .show(ui, |ui| {
                self.header(ui);
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.pairing.is_some() {
                            self.connected_screen(ui);
                        } else {
                            self.pairing_screen(ui);
                        }
                        ui.add_space(4.0);
                        self.footer(ui);
                    });
            });

        // two frames drawn: this version works, so the update can be kept
        if self.frames < 2 {
            self.frames += 1;
            ui.ctx().request_repaint();
        } else if let Some(marker) = self.started_marker.take() {
            if let Ok(exe) = std::env::current_exe() {
                update::report_started(&marker, &exe);
            }
        }
        #[cfg(debug_assertions)]
        crate::app::screenshot::run(ui.ctx());
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG.to_normalized_gamma_f32()
    }
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        let v = &mut s.visuals;
        v.override_text_color = Some(TEXT);
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.extreme_bg_color = BG;
        v.selection.bg_fill = ACCENT.gamma_multiply(0.35);
        v.selection.stroke = Stroke::new(1.0, TEXT);
        for w in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = CornerRadius::same(7);
        }
        v.widgets.inactive.weak_bg_fill = CARD2;
        v.widgets.inactive.bg_fill = CARD2;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, LINE);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        s.spacing.item_spacing = egui::vec2(8.0, 7.0);
        s.spacing.button_padding = egui::vec2(12.0, 5.0);
        for (style, font) in &mut s.text_styles {
            font.size = match style {
                egui::TextStyle::Small => 11.0,
                egui::TextStyle::Heading => 18.0,
                egui::TextStyle::Monospace => 12.5,
                _ => 14.0,
            };
        }
    });
}

fn card(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(title.to_uppercase())
                    .size(11.0)
                    .color(DIM)
                    .strong(),
            );
            body(ui);
        });
    ui.add_space(3.0);
}

fn hint(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(DIM)).wrap());
}

fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).color(OK))
        .fill(Color32::from_rgb(0x1d, 0x38, 0x31))
        .stroke(Stroke::new(1.0, OK.gamma_multiply(0.45)))
}

/// Development only: `OMLX_DEV_SHOT=file.bmp` saves the window after
/// `OMLX_DEV_SHOT_AFTER` seconds (default 3) and quits.
#[cfg(debug_assertions)]
mod screenshot {
    use super::*;
    use std::sync::OnceLock;

    pub fn run(ctx: &egui::Context) {
        static START: OnceLock<Instant> = OnceLock::new();
        static ASKED: OnceLock<()> = OnceLock::new();
        let Ok(path) = std::env::var("OMLX_DEV_SHOT") else {
            return;
        };
        let after = std::env::var("OMLX_DEV_SHOT_AFTER")
            .ok()
            .and_then(|s| s.parse().ok());
        let start = START.get_or_init(Instant::now);
        if start.elapsed() >= Duration::from_secs(after.unwrap_or(3)) && ASKED.set(()).is_ok() {
            let done = egui::ScreenshotCallback::new(move |image| {
                let _ = std::fs::write(&path, bmp(&image));
                std::process::exit(0);
            });
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(done));
        }
        ctx.request_repaint_after(Duration::from_millis(200));
    }

    fn bmp(image: &egui::ColorImage) -> Vec<u8> {
        let [w, h] = image.resolution();
        let mut out = Vec::with_capacity(54 + w * h * 4);
        out.extend(b"BM");
        out.extend(((54 + w * h * 4) as u32).to_le_bytes());
        out.extend([0; 4]);
        out.extend(54u32.to_le_bytes());
        out.extend(40u32.to_le_bytes());
        out.extend((w as i32).to_le_bytes());
        out.extend((-(h as i32)).to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend([0; 24]);
        for p in image.pixels() {
            out.extend([p.b(), p.g(), p.r(), 255]);
        }
        out
    }
}
