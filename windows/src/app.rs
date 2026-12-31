//! The window. Everything that touches the network or the disk runs on another
//! thread and reports back over a channel.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke};
use omlx_client::client::{self, Model, Problem, ProblemKind};
use omlx_client::discover::{self, Host};
use omlx_client::easy_pair::{self, Failure, Hello, Paired};
use omlx_client::hermes::{self, Profile, Target};
use omlx_client::history::{self, Counts, Snapshot};
use omlx_client::live::{self, Gauge, Shows};
use omlx_client::pairing::Pairing;
use omlx_client::store::{self, secret, Settings};
use omlx_client::usage::{self, Stats, Usage};
use omlx_client::{net, report, update, wsl, VERSION};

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
/// How often this PC's token history is brought up to date.
const HISTORY: Duration = Duration::from_secs(30);
/// How long to look before saying nothing was found.
const PATIENCE: Duration = Duration::from_secs(5);
/// The models API port, where a typed address does not come with one.
const API_PORT: u16 = 8000;

enum Msg {
    /// The model list, the address it needed, and the address to remember.
    Paired(
        u64,
        Pairing,
        Result<Vec<Model>, Problem>,
        Option<Ipv4Addr>,
        Option<Ipv4Addr>,
    ),
    Models(
        u64,
        Result<Vec<Model>, Problem>,
        Option<Ipv4Addr>,
        Option<Stats>,
    ),
    Tested(u64, String, Result<Option<f64>, String>),
    Live(u64, Option<live::Reading>),
    Profiles(Vec<Profile>),
    Applied(u64, Result<hermes::Applied, String>),
    Wsl(u64, Vec<wsl::Install>, Option<IpAddr>),
    Hosts(u64, Result<Vec<Host>, String>),
    Swept(u64, Ipv4Addr, Hello),
    SweepDone(u64),
    Number(u64, String),
    Approved(u64, Result<Paired, Failure>),
    Report(String),
    History(Result<Snapshot, String>),
}

/// A background search that stops when this is dropped.
struct Search {
    id: u64,
    stop: Arc<AtomicBool>,
    since: Instant,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// A click-to-connect attempt under way.
struct Attempt {
    id: u64,
    subject: report::Subject,
    label: String,
    number: Option<String>,
    cancel: Arc<AtomicBool>,
    thread: JoinHandle<()>,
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
    usage: Usage,
    gauge: Gauge,
    live_polling: bool,
    last_live: Option<Instant>,
    polling: bool,
    last_poll: Option<Instant>,
    /// This PC's tokens, None until first counted.
    history: Option<Snapshot>,
    counting: bool,
    last_count: Option<Instant>,

    code: String,
    connecting: bool,
    pair_note: Note,
    next_id: u64,
    browse: Option<Search>,
    hosts: Vec<Host>,
    find_note: Note,
    /// "Search harder", and what it has turned up.
    sweep: Option<Search>,
    sweeping: bool,
    swept: Vec<Host>,
    attempt: Option<Attempt>,
    /// The failure on show, for "Copy details".
    failed: Option<report::Subject>,
    copy_note: Note,
    /// The address needed to reach the host, None while its name works.
    via: Option<Ipv4Addr>,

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
            usage: Usage::default(),
            gauge: Gauge::default(),
            live_polling: false,
            last_live: None,
            polling: false,
            last_poll: None,
            history: None,
            counting: false,
            last_count: None,
            code: String::new(),
            connecting: false,
            pair_note: Note::default(),
            next_id: 0,
            browse: None,
            hosts: Vec::new(),
            find_note: Note::default(),
            sweep: None,
            sweeping: false,
            swept: Vec::new(),
            attempt: None,
            failed: None,
            copy_note: Note::default(),
            via: None,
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
        self.spawn_many(move |send| send(work()));
    }

    /// Like `spawn`, for work that reports more than once.
    fn spawn_many(
        &self,
        work: impl FnOnce(&(dyn Fn(Msg) + Sync)) + Send + 'static,
    ) -> JoinHandle<()> {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            work(&move |msg| {
                let _ = tx.send(msg);
                ctx.request_repaint();
            });
        })
    }

    /// Start using `p`: forget what was known of any other host.
    fn connected_to(&mut self, p: Pairing) {
        self.generation += 1;
        if self.pairing.as_ref().map(Pairing::origin) != Some(p.origin()) {
            self.save_max();
            self.usage = Usage::default();
            let max = lock(&self.settings).best_tps.get(&p.origin()).copied();
            self.gauge = Gauge::new(max);
        }
        self.live_polling = false;
        self.last_live = None;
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
        self.via = None;
        self.failed = None;
        self.copy_note.clear();
        self.last_count = None;
        self.refresh_hermes();
    }

    /// What is in the box: a pairing code, or an address to connect to.
    fn pair(&mut self) {
        if let Some(p) = Pairing::parse(&self.code) {
            self.cancel_attempt();
            self.verify(p, None);
        } else if let Some((host, port)) = net::parse_address(&self.code) {
            // the Mac shows its models address, with that port
            let port = port.filter(|p| *p != API_PORT).unwrap_or(easy_pair::PORT);
            self.connect_to(host.clone(), Some(host), Vec::new(), API_PORT, port);
        } else {
            self.failed = None;
            self.pair_note.set(
                CRIT,
                "That isn't a pairing code or an address. A code starts with omlx:// (use Copy pairing code on the Mac).",
            );
        }
    }

    /// Start click-to-connect. With no `addresses`, `name` is looked up.
    fn connect_to(
        &mut self,
        label: String,
        name: Option<String>,
        addresses: Vec<Ipv4Addr>,
        api_port: u16,
        pair_port: u16,
    ) {
        self.cancel_attempt();
        self.pair_note.clear();
        self.copy_note.clear();
        self.failed = None;
        self.next_id += 1;
        let id = self.next_id;
        let cancel = Arc::new(AtomicBool::new(false));
        let subject = report::Subject {
            problem: String::new(),
            name: name.clone(),
            addresses: addresses.clone(),
            api_port,
            pair_port,
            found: self.rows().len(),
        };
        let stop = cancel.clone();
        let thread = self.spawn_many(move |send| {
            let mut addresses = addresses;
            if addresses.is_empty() {
                addresses = name.as_deref().map(net::resolve).unwrap_or_default();
            }
            let hosts: Vec<SocketAddr> = addresses
                .into_iter()
                .map(|ip| (ip, pair_port).into())
                .collect();
            let outcome = easy_pair::pair(
                &hosts,
                &easy_pair::computer_name(),
                &stop,
                Duration::from_secs(1),
                |number| send(Msg::Number(id, number.to_string())),
            );
            send(Msg::Approved(id, outcome));
        });
        self.attempt = Some(Attempt {
            id,
            subject,
            label,
            number: None,
            cancel,
            thread,
        });
    }

    fn cancel_attempt(&mut self) {
        if let Some(a) = self.attempt.take() {
            a.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn approved(&mut self, result: Result<Paired, Failure>) {
        let Some(attempt) = self.attempt.take() else {
            return;
        };
        match result {
            Ok(paired) => {
                let ip = match paired.address.ip() {
                    IpAddr::V4(ip) => Some(ip),
                    IpAddr::V6(_) => None,
                };
                self.verify(paired.pairing, ip);
            }
            Err(Failure::Cancelled) => {}
            Err(failure) => {
                let text = failure.text(&attempt.label);
                self.failed = Some(report::Subject {
                    problem: text.clone(),
                    ..attempt.subject
                });
                self.pair_note.set(CRIT, text);
            }
        }
    }

    /// Check a pairing against its host, then remember it. `clicked` is the
    /// address click-to-connect reached.
    fn verify(&mut self, p: Pairing, clicked: Option<Ipv4Addr>) {
        self.connecting = true;
        self.generation += 1;
        self.polling = false;
        self.live_polling = false;
        self.failed = None;
        self.pair_note
            .set(DIM, format!("Connecting to {}...", p.host));
        let generation = self.generation;
        let remembered = clicked.or_else(|| {
            let s = lock(&self.settings);
            s.address.filter(|_| s.origin == Some(p.origin()))
        });
        self.spawn(move || {
            let (result, via) = client::models(&p, remembered);
            let address = via.or(remembered).or_else(|| {
                match result.is_ok().then(|| client::host_ipv4(&p)).flatten() {
                    Some(IpAddr::V4(ip)) => Some(ip),
                    _ => None,
                }
            });
            Msg::Paired(generation, p, result, via, address)
        });
    }

    /// A rejected key is not saved; an unreachable host is, to retry later.
    fn paired(
        &mut self,
        p: Pairing,
        result: Result<Vec<Model>, Problem>,
        via: Option<Ipv4Addr>,
        address: Option<Ipv4Addr>,
    ) {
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
                s.address = address;
                s.save()
            })
        };
        let host = p.host.clone();
        self.code.clear();
        self.connected_to(p);
        self.via = via;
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
                self.got_models(Ok(models), via);
                // ask for the usage now rather than a whole interval from now
                self.last_poll = None;
            }
            Err(problem) => {
                self.pair_note
                    .set(WARN, format!("Saved. {}{note}", problem.detail));
                self.got_models(Err(problem), via);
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
        let remembered = lock(&self.settings).address;
        self.spawn(move || {
            let (result, via) = client::models(&p, remembered);
            // one message, so that an older status can never arrive after a newer one
            let status = result
                .is_ok()
                .then(|| client::status_at(&client::base_url(&p, via), &p))
                .flatten();
            Msg::Models(generation, result, via, status)
        });
    }

    /// Keep the address that worked, for when nothing else finds the host.
    fn remember(&mut self, ip: Ipv4Addr) {
        let _writes = lock(&FILE_WRITES);
        let mut s = lock(&self.settings);
        if s.address != Some(ip) {
            s.address = Some(ip);
            // the next pairing or success saves it again if this fails
            let _ = s.save();
        }
    }

    /// Ask the host how fast it is going.
    fn poll_live(&mut self) {
        let Some(p) = self.pairing.clone() else {
            return;
        };
        self.live_polling = true;
        self.last_live = Some(Instant::now());
        let (via, generation) = (self.via, self.generation);
        self.spawn(move || {
            let reading = client::live_at(&client::live_url(&p, via), &p);
            Msg::Live(generation, reading)
        });
    }

    /// Write the current host's maximum with its settings.
    fn save_max(&mut self) {
        let Some(origin) = self.pairing.as_ref().map(Pairing::origin) else {
            return;
        };
        let _writes = lock(&FILE_WRITES);
        let mut s = lock(&self.settings);
        let changed = match self.gauge.max() {
            Some(max) => s.best_tps.insert(origin, max) != Some(max),
            None => s.best_tps.remove(&origin).is_some(),
        };
        if changed {
            // the next change writes it again if this fails
            let _ = s.save();
        }
    }

    fn got_models(&mut self, result: Result<Vec<Model>, Problem>, via: Option<Ipv4Addr>) {
        self.polling = false;
        self.last_poll = Some(Instant::now());
        match result {
            Ok(models) => {
                self.via = via;
                if let Some(ip) = via {
                    self.remember(ip);
                }
                self.failed = None;
                self.copy_note.clear();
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

    /// Add what Hermes on this PC has used to the history.
    fn count_history(&mut self) {
        let (Some(p), Some(dir)) = (&self.pairing, store::data_dir()) else {
            return;
        };
        let known = lock(&self.settings).address;
        let mut hosts = vec![format!("{}:{}", p.host, p.port)];
        let addresses = known.into_iter().chain(self.via);
        hosts.extend(addresses.map(|ip| format!("{ip}:{}", p.port)));
        self.counting = true;
        self.last_count = Some(Instant::now());
        let root = self.hermes_root.clone();
        self.spawn(move || {
            let profiles = root.map(|r| hermes::discover(&r)).unwrap_or_default();
            let homes: Vec<PathBuf> = profiles.into_iter().map(|p| p.home).collect();
            let file = dir.join("history.json");
            Msg::History(history::refresh(&file, &homes, &hosts, &FILE_WRITES))
        });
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

    /// Look for hosts for as long as the unpaired screen is up.
    fn discovery(&mut self) {
        if self.pairing.is_some() {
            self.browse = None;
            self.sweep = None;
            self.sweeping = false;
            self.hosts.clear();
            self.swept.clear();
            self.find_note.clear();
        } else if self.browse.is_none() {
            self.next_id += 1;
            let (id, stop) = (self.next_id, Arc::new(AtomicBool::new(false)));
            self.browse = Some(Search {
                id,
                stop: stop.clone(),
                since: Instant::now(),
            });
            self.spawn_many(move |send| {
                discover::browse(&stop, |hosts| send(Msg::Hosts(id, hosts)));
            });
        }
    }

    fn search_harder(&mut self) {
        self.next_id += 1;
        let (id, stop) = (self.next_id, Arc::new(AtomicBool::new(false)));
        self.sweep = Some(Search {
            id,
            stop: stop.clone(),
            since: Instant::now(),
        });
        self.sweeping = true;
        self.swept.clear();
        self.spawn_many(move |send| {
            let targets = net::sweep_targets(&net::adapters());
            easy_pair::sweep(&targets, easy_pair::PORT, &stop, |ip, hello| {
                send(Msg::Swept(id, ip, hello));
            });
            send(Msg::SweepDone(id));
        });
    }

    /// Hosts from Bonjour, then those only the search found.
    fn rows(&self) -> Vec<Host> {
        let mut rows = self.hosts.clone();
        for h in &self.swept {
            if !rows
                .iter()
                .any(|r| h.addresses.iter().any(|a| r.addresses.contains(a)))
            {
                rows.push(h.clone());
            }
        }
        rows
    }

    fn nothing_found(&self) -> bool {
        self.rows().is_empty()
            && self
                .browse
                .as_ref()
                .is_some_and(|b| b.since.elapsed() >= PATIENCE)
    }

    fn copy_details(&mut self) {
        let subject = self.failed.clone().unwrap_or_else(|| report::Subject {
            problem: if self.sweep.is_some() {
                "No Mac found, also after Search harder.".into()
            } else {
                "No Mac found.".into()
            },
            name: None,
            addresses: Vec::new(),
            api_port: API_PORT,
            pair_port: easy_pair::PORT,
            found: 0,
        });
        self.copy_note.set(DIM, "Gathering details...");
        self.spawn(move || Msg::Report(report::build(&subject)));
    }

    fn receive(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Paired(g, p, result, via, address) if g == self.generation => {
                    self.paired(p, result, via, address)
                }
                Msg::Models(g, result, via, status) if g == self.generation => {
                    if result.is_ok() {
                        self.usage.update(status);
                    }
                    self.got_models(result, via)
                }
                Msg::Tested(g, model, result) if g == self.generation => {
                    self.testing = None;
                    match result {
                        Ok(tps) => {
                            let speed = tps
                                .map(|v| format!(", {v:.0} tok/s"))
                                .unwrap_or_default();
                            self.test_note.set(OK, format!("{model} answered{speed}."));
                            if let Some(v) = tps {
                                self.gauge.test_speed(v, Instant::now());
                            }
                        }
                        Err(e) => self.test_note.set(CRIT, e),
                    }
                }
                Msg::Live(g, reading) if g == self.generation => {
                    self.live_polling = false;
                    self.gauge.sample(reading, Instant::now());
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
                Msg::Hosts(id, found) if self.browse.as_ref().is_some_and(|b| b.id == id) => {
                    match found {
                        Ok(hosts) => {
                            self.hosts = hosts;
                            self.find_note.clear();
                        }
                        Err(e) => self
                            .find_note
                            .set(CRIT, format!("Could not search the network: {e}")),
                    }
                }
                Msg::Swept(id, ip, hello) if self.sweep.as_ref().is_some_and(|b| b.id == id) => {
                    self.swept.push(Host {
                        name: hello.name,
                        hostname: String::new(),
                        port: hello.port,
                        addresses: vec![ip],
                    });
                }
                Msg::SweepDone(id) if self.sweep.as_ref().is_some_and(|b| b.id == id) => {
                    self.sweeping = false;
                }
                Msg::Number(id, number) => {
                    if let Some(a) = self.attempt.as_mut().filter(|a| a.id == id) {
                        a.number = Some(number);
                    }
                }
                Msg::Approved(id, result) if self.attempt.as_ref().is_some_and(|a| a.id == id) => {
                    self.approved(result)
                }
                Msg::Report(text) => {
                    self.ctx.copy_text(text);
                    self.copy_note
                        .set(DIM, "Copied. Paste it to whoever is helping.");
                }
                Msg::History(result) => {
                    self.counting = false;
                    match result {
                        Ok(counted) => self.history = Some(counted),
                        // the figures already shown still stand
                        Err(e) => self.history.get_or_insert_default().problem = Some(e),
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
        hint(ui, "Type the Mac's address, or paste the pairing code from its Network tab (turn sharing on, then Copy pairing code).");
        // an address is readable while typed; anything else may hold the key
        let secret = !self.code.is_empty()
            && net::parse_address(self.code.trim().trim_end_matches(':')).is_none();
        let field = ui.add(
            egui::TextEdit::singleline(&mut self.code)
                .password(secret)
                .hint_text("address or omlx://... code")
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
        if self.failed.is_some() || self.nothing_found() {
            self.details_link(ui);
        }
    }

    fn details_link(&mut self, ui: &mut egui::Ui) {
        if ui.link("Copy details").clicked() {
            self.copy_details();
        }
        self.copy_note.show(ui);
    }

    fn attempt_card(&mut self, ui: &mut egui::Ui) {
        let Some(a) = &self.attempt else {
            return;
        };
        let (label, number) = (a.label.clone(), a.number.clone());
        let mut cancel = false;
        card(ui, &format!("Connecting to {label}"), |ui| {
            match number {
                Some(n) => {
                    ui.vertical_centered(|ui| {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(easy_pair::spaced(&n))
                                .size(52.0)
                                .strong()
                                .monospace(),
                        );
                        ui.add_space(8.0);
                    });
                    ui.add(
                        egui::Label::new(
                            "Check that your Mac shows this number, then press Allow there",
                        )
                        .wrap(),
                    );
                }
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        hint(ui, "Contacting the Mac...");
                    });
                }
            }
            cancel = ui.button("Cancel").clicked();
        });
        if cancel {
            self.cancel_attempt();
        }
    }

    fn pairing_screen(&mut self, ui: &mut egui::Ui) {
        if self.attempt.is_some() {
            self.attempt_card(ui);
            return;
        }
        card(ui, "Macs on your network", |ui| self.hosts_list(ui));
        card(ui, "Or connect by address or code", |ui| {
            self.pairing_form(ui)
        });
    }

    fn hosts_list(&mut self, ui: &mut egui::Ui) {
        let rows = self.rows();
        let patient = self
            .browse
            .as_ref()
            .is_some_and(|b| b.since.elapsed() < PATIENCE);
        let mut clicked = None;
        for h in &rows {
            let name = [h.name.as_str(), h.hostname.as_str(), "A Mac"]
                .into_iter()
                .find(|n| !n.is_empty())
                .unwrap_or_default();
            let address = h
                .addresses
                .first()
                .map_or_else(|| h.hostname.clone(), Ipv4Addr::to_string);
            egui::Sides::new().shrink_left().truncate().show(
                ui,
                |ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(name).strong());
                        hint(ui, &address);
                    });
                },
                |ui| {
                    if ui
                        .add_enabled(!self.connecting, primary("Connect"))
                        .clicked()
                    {
                        clicked = Some((name.to_string(), h.clone()));
                    }
                },
            );
        }
        if rows.is_empty() {
            if patient {
                ui.horizontal(|ui| {
                    ui.spinner();
                    hint(ui, "Looking for Macs that are sharing...");
                });
            } else {
                ui.label("No Mac found yet.");
                hint(ui, "Turn sharing on in oMLX Widget on the Mac. Check that both computers are on the same network, and that Windows marks this network as Private (Settings, Network & internet).");
            }
        }
        self.find_note.show(ui);
        if (rows.is_empty() && !patient) || self.sweep.is_some() {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!self.sweeping, egui::Button::new("Search harder"))
                    .clicked()
                {
                    self.search_harder();
                }
                if self.sweeping {
                    ui.spinner();
                }
            });
            if self.sweep.is_some() && !self.sweeping && self.swept.is_empty() {
                hint(ui, "The search found nothing. Type the Mac's IP address below (on the Mac: System Settings, Network).");
            }
        }
        if let Some((label, h)) = clicked {
            let name = (!h.hostname.is_empty()).then_some(h.hostname);
            self.connect_to(label, name, h.addresses, h.port, easy_pair::PORT);
        }
    }

    fn connected_screen(&mut self, ui: &mut egui::Ui) {
        let Some(p) = self.pairing.clone() else {
            return;
        };
        let connected = matches!(self.remote, Remote::Connected);
        let rejected =
            matches!(&self.remote, Remote::Trouble(t) if t.kind == ProblemKind::Rejected);

        self.attempt_card(ui);
        let mut details = false;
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
                    if let Some(ip) = self.via {
                        hint(ui, &format!("Using {ip}: this PC cannot reach the name."));
                    }
                    if loaded.is_empty() {
                        hint(ui, "Nothing loaded right now.");
                    } else {
                        hint(ui, &format!("Loaded: {}", loaded.join(", ")));
                    }
                }
                Remote::Trouble(t) => {
                    let unreachable = t.kind == ProblemKind::Unreachable;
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
                    if unreachable {
                        details = ui.link("Copy details").clicked();
                        self.copy_note.show(ui);
                    }
                }
            }
            // the outcome of the pairing just made
            if connected {
                self.pair_note.show(ui);
            }
        });

        if details {
            let detail = match &self.remote {
                Remote::Trouble(t) => t.detail.clone(),
                _ => String::new(),
            };
            self.failed = Some(report::Subject {
                problem: detail,
                name: Some(p.host.clone()),
                addresses: lock(&self.settings).address.into_iter().collect(),
                api_port: p.port,
                pair_port: easy_pair::PORT,
                found: 0,
            });
            self.copy_details();
        }

        if connected {
            let mut reset = false;
            card(ui, "Usage", |ui| {
                reset = usage_card(ui, &self.usage, &self.gauge)
            });
            if reset {
                self.gauge.reset();
                self.save_max();
            }
        }

        if !rejected {
            let wsl = !self.wsl.is_empty();
            card(ui, "This PC's tokens", |ui| {
                history_card(ui, self.history.as_ref(), wsl)
            });
        }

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
                    let via = self.via;
                    self.spawn(move || {
                        let result = client::chat_test(&p, via, &model);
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
        // Hermes looks names up as this app does, so give it what worked here
        let (origin, key) = (client::base_url(p, self.via), p.key.clone());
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
        let address = self.via.map(IpAddr::V4).or(self.host_ip);
        let host = address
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
        if address.is_some() {
            hint(ui, "It uses the host's current IP address, because WSL cannot look up .local names. Copy it again if the address changes.");
        }
    }

    fn forget(&mut self) {
        self.confirm_forget = None;
        self.save_max();
        self.live_polling = false;
        let result = {
            let _writes = lock(&FILE_WRITES);
            secret::delete(secret::TARGET).and_then(|_| {
                let mut s = lock(&self.settings);
                s.origin = None;
                s.address = None;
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
        self.connecting = false;
        self.via = None;
        self.failed = None;
        self.copy_note.clear();
        self.cancel_attempt();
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
        self.discovery();
        if let Some(b) = &self.browse {
            let left = PATIENCE.saturating_sub(b.since.elapsed());
            if !left.is_zero() {
                ctx.request_repaint_after(left);
            }
        }
        let rejected =
            matches!(&self.remote, Remote::Trouble(p) if p.kind == ProblemKind::Rejected);
        // a rejected key is not retried until the user acts
        if self.pairing.is_some() && !rejected {
            if self.last_poll.is_none_or(|t| t.elapsed() >= POLL) {
                self.poll();
            }
            ctx.request_repaint_after(POLL);
        }
        // live speed, only while it can be seen
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        if self.pairing.is_some() && matches!(self.remote, Remote::Connected) && !minimized {
            let interval = self.gauge.interval();
            if !self.live_polling && self.last_live.is_none_or(|t| t.elapsed() >= interval) {
                self.poll_live();
            }
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if self.gauge.due_save(Instant::now(), false) {
            self.save_max();
        }
        // whether or not the Mac answers: the history is this PC's own
        if self.pairing.is_some() {
            if !self.counting && self.last_count.is_none_or(|t| t.elapsed() >= HISTORY) {
                self.count_history();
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

    fn on_exit(&mut self) {
        if self.gauge.due_save(Instant::now(), true) {
            self.save_max();
        }
        // so the Mac does not keep asking about a PC that has gone
        if let Some(a) = self.attempt.take() {
            a.cancel.store(true, Ordering::Relaxed);
            let _ = a.thread.join();
        }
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

/// The Usage card. True if "Reset max" was clicked.
fn usage_card(ui: &mut egui::Ui, u: &Usage, gauge: &Gauge) -> bool {
    let average = u.now.and_then(|s| s.writing);
    let view = gauge.view(average, Instant::now());
    speedometer(ui, &view, average);

    let mut reset = false;
    ui.horizontal(|ui| {
        let shown = |v: Option<f64>| v.map(live::short).unwrap_or_else(|| "—".into());
        ui.label(format!("Max average {}", shown(gauge.max())))
            .on_hover_text("The best speed held for 5 seconds. The end of the dial.");
        ui.add_space(6.0);
        ui.label(format!("Average {}", shown(average)))
            .on_hover_text("Writing speed since the server started");
        ui.add_space(6.0);
        if gauge.max().is_some() {
            reset = ui.link("Reset max").clicked();
        }
    });
    if gauge.unavailable() {
        warning(ui, "The needle shows the average. For the current speed, open oMLX Widget 2.3.0 or later on the Mac.");
    }

    let Some(now) = u.now else {
        hint(ui, "Usage is not available from this Mac.");
        return reset;
    };
    hint(
        ui,
        &format!("Reading {} on average", usage::speed(now.reading)),
    );
    ui.add_space(2.0);
    let total = now.totals;
    let started = now.uptime.map(usage::ago).unwrap_or_default();
    ui.columns(3, |c| {
        hint(&mut c[1], "Since you opened this");
        hint(&mut c[2], "Since server start");
        hint(&mut c[2], &started);
    });
    for (name, opened, all) in [
        ("In", u.opened.prompt, total.prompt),
        ("of which reused", u.opened.cached, total.cached),
        ("Out", u.opened.completion, total.completion),
        ("Requests", u.opened.requests, total.requests),
    ] {
        ui.columns(3, |c| {
            hint(&mut c[0], name);
            c[1].label(usage::compact(opened));
            c[2].label(usage::compact(all));
        });
    }
    if let Some(busy) = usage::busy(now.active, now.waiting) {
        ui.label(RichText::new(busy).color(ACCENT));
    }
    hint(
        ui,
        "These count every computer using this Mac. Updates when a reply finishes.",
    );
    reset
}

/// The "This PC's tokens" card. `wsl` if there is a Hermes it cannot count.
fn history_card(ui: &mut egui::Ui, history: Option<&Snapshot>, wsl: bool) {
    let Some(h) = history else {
        hint(ui, "Counting...");
        return;
    };
    let total = h.total;
    let outdated = h.too_old && !h.found;
    if total != Counts::default() {
        ui.label(RichText::new(usage::compact(total.tokens())).size(26.0));
        if let Some(day) = &h.first_day {
            hint(ui, &format!("tokens since {day}"));
        }
        let (today, week) = (h.today(), h.week());
        ui.columns(4, |c| {
            hint(&mut c[1], "Today");
            hint(&mut c[2], "7 days");
            hint(&mut c[3], "Lifetime");
        });
        for (name, today, week, all) in [
            ("In", today.prompt, week.prompt, total.prompt),
            ("of which reused", today.cached, week.cached, total.cached),
            ("Out", today.output, week.output, total.output),
            ("Requests", today.requests, week.requests, total.requests),
        ] {
            ui.columns(4, |c| {
                hint(&mut c[0], name);
                c[1].label(usage::compact(today));
                c[2].label(usage::compact(week));
                c[3].label(usage::compact(all));
            });
        }
        day_chart(ui, &h.days);
        hint(ui, "Last 30 days");
    } else if !outdated && h.problem.is_none() {
        hint(
            ui,
            "Nothing yet. Tokens appear here after Hermes on this PC uses oMLX.",
        );
    }
    if outdated {
        hint(
            ui,
            "Update Hermes to see this PC's tokens: this version doesn't record them.",
        );
    }
    if let Some(problem) = &h.problem {
        warning(ui, problem);
    }
    hint(
        ui,
        "Counts Hermes on this PC using oMLX. Kept here even if Hermes deletes old chats.",
    );
    if wsl {
        hint(ui, "Hermes inside WSL is not counted.");
    }
}

/// A bar for each day's tokens in and out.
fn day_chart(ui: &mut egui::Ui, days: &[(String, Counts)]) {
    const HEIGHT: f32 = 48.0;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), HEIGHT),
        egui::Sense::hover(),
    );
    let most = days.iter().map(|(_, c)| c.tokens()).max().unwrap_or(0);
    let step = rect.width() / days.len().max(1) as f32;
    for (i, (day, counts)) in days.iter().enumerate() {
        let left = rect.left() + step * i as f32;
        let (height, color) = match counts.tokens() {
            0 => (1.0, LINE),
            n => ((HEIGHT * (n as f32 / most as f32)).max(2.0), ACCENT),
        };
        let bar = egui::Rect::from_min_max(
            egui::pos2(left + 1.0, rect.bottom() - height),
            egui::pos2(left + step - 1.0, rect.bottom()),
        );
        ui.painter().rect_filled(bar, CornerRadius::same(1), color);
        let column =
            egui::Rect::from_min_size(egui::pos2(left, rect.top()), egui::vec2(step, HEIGHT));
        let text = format!(
            "{day}: {} in, {} out",
            usage::compact(counts.prompt),
            usage::compact(counts.output)
        );
        ui.interact(column, ui.scope_id().with(("day", i)), egui::Sense::hover())
            .on_hover_text(text);
    }
}

/// A 240 degree dial whose far end is the best average speed.
fn speedometer(ui: &mut egui::Ui, view: &live::View, average: Option<f64>) {
    const RADIUS: f32 = 96.0;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 194.0),
        egui::Sense::hover(),
    );
    let centre = egui::pos2(rect.center().x, rect.top() + RADIUS + 8.0);
    // fraction 0 is down to the left, 1 is down to the right
    let at = |f: f32, r: f32| {
        let a = (150.0 + 240.0 * f).to_radians();
        centre + egui::vec2(a.cos(), a.sin()) * r
    };
    // eases towards each new sample, and repaints only while moving
    let target = view.fraction(view.value.unwrap_or(0.0)) as f32;
    let f = ui
        .ctx()
        .animate_value_with_time(ui.scope_id().with("needle"), target, 0.6);

    let painter = ui.painter();
    let arc = |to: f32, color: Color32| {
        let points = (0..=60).map(|i| at(to * i as f32 / 60.0, RADIUS)).collect();
        painter.add(egui::Shape::line(points, Stroke::new(9.0, color)));
    };
    arc(1.0, LINE);
    if f > 0.001 {
        arc(f, ACCENT);
    }
    let text = |pos: egui::Pos2, text: String, size: f32, color: Color32| {
        let font = egui::FontId::proportional(size);
        painter.text(pos, egui::Align2::CENTER_CENTER, text, font, color);
    };
    for i in 0..=4 {
        let part = i as f32 / 4.0;
        let label = live::short(view.full * f64::from(part));
        text(at(part, RADIUS - 20.0), label, 11.0, DIM);
    }
    if let Some(avg) = average {
        let part = view.fraction(avg) as f32;
        let ends = [at(part, RADIUS - 8.0), at(part, RADIUS + 8.0)];
        painter.line_segment(ends, Stroke::new(2.0, TEXT));
    }
    painter.line_segment([centre, at(f, RADIUS - 34.0)], Stroke::new(3.0, TEXT));
    painter.circle_filled(centre, 6.0, TEXT);

    let below = |dy: f32| centre + egui::vec2(0.0, dy);
    let value = view.value.map(live::short).unwrap_or_else(|| "—".into());
    text(below(36.0), value, 30.0, TEXT);
    text(below(56.0), "tok/s".into(), 11.0, DIM);
    let shows = match view.shows {
        Shows::Waiting => "",
        Shows::Writing => "Writing",
        Shows::Reading => "Reading the prompt",
        Shows::Idle => "Idle",
        Shows::Average => "Average",
        Shows::Test => "Last test",
    };
    text(below(76.0), shows.into(), 13.0, DIM);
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

fn warning(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(WARN)).wrap());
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
