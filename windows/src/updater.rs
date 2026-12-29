//! The background thread that checks for updates at start and daily.

use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use eframe::egui;
use omlx_client::store::Settings;
use omlx_client::update::{self, InstallError, Release};
use omlx_client::VERSION;

/// Held while writing files, so an update never exits half way through one.
pub static FILE_WRITES: Mutex<()> = Mutex::new(());

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Debug, Default)]
pub enum Status {
    #[default]
    Checking,
    UpToDate,
    Available(Release),
    Installing(String),
    Failed(String, Option<Release>),
}

pub enum Command {
    Check,
    Install,
    /// The "install automatically" setting was turned on.
    AutoChanged,
}

pub struct Updater {
    pub status: Arc<Mutex<Status>>,
    pub commands: Sender<Command>,
}

impl Updater {
    pub fn start(ctx: egui::Context, settings: Arc<Mutex<Settings>>) -> Updater {
        let status = Arc::new(Mutex::new(Status::default()));
        let shared = status.clone();
        let (commands, inbox) = channel();
        std::thread::spawn(move || {
            let set = |s: Status| {
                *lock(&shared) = s;
                ctx.request_repaint();
            };
            let mut command = Some(Command::Check);
            let mut checked = SystemTime::now();
            let mut offer: Option<Release> = None;
            loop {
                let mut install = false;
                match command.take() {
                    Some(Command::Check) => {
                        checked = SystemTime::now();
                        set(Status::Checking);
                        match update::check(VERSION) {
                            Ok(found) => {
                                offer = found;
                                set(offer.clone().map_or(Status::UpToDate, Status::Available));
                                install = may_auto_install(&offer, &settings);
                            }
                            Err(e) => set(Status::Failed(e, offer.clone())),
                        }
                    }
                    Some(Command::Install) => install = true,
                    Some(Command::AutoChanged) => install = may_auto_install(&offer, &settings),
                    None => {}
                }
                if let (true, true, Some(release)) = (install, cfg!(windows), offer.clone()) {
                    set(Status::Installing(release.version.clone()));
                    match std::env::current_exe() {
                        Err(e) => set(Status::Failed(e.to_string(), Some(release))),
                        Ok(exe) => match update::install(&release, &exe) {
                            Ok(()) => {
                                // the new version is running; leave once no write is under way
                                let _writes = lock(&FILE_WRITES);
                                std::process::exit(0);
                            }
                            Err(InstallError::Retry(e)) => set(Status::Failed(e, Some(release))),
                            Err(InstallError::Broken(e)) => {
                                let mut s = lock(&settings);
                                s.failed_version = Some(release.version.clone());
                                let _ = s.save();
                                drop(s);
                                set(Status::Failed(e, Some(release)));
                            }
                        },
                    }
                }
                // wake hourly: a sleeping PC does not advance a single long wait
                match inbox.recv_timeout(Duration::from_secs(3600)) {
                    Ok(c) => command = Some(c),
                    Err(RecvTimeoutError::Timeout) => {
                        let age = checked.elapsed().unwrap_or(Duration::MAX);
                        if age >= Duration::from_secs(24 * 3600) {
                            command = Some(Command::Check);
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Updater { status, commands }
    }
}

fn may_auto_install(offer: &Option<Release>, settings: &Mutex<Settings>) -> bool {
    let s = lock(settings);
    s.auto_update
        && offer
            .as_ref()
            .is_some_and(|r| s.failed_version.as_ref() != Some(&r.version))
}
