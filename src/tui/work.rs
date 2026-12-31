//! The work beside the screen. One thread with one runtime for as long as the app lives, because
//! on Linux the tests end with the thread that started them.

use super::data::{Listing, read_detail, read_listing};
use super::state::Event;
use crate::config::UserSettings;
use crate::runs::{self, RunId};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_util::sync::CancellationToken;

/// What the screen asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Order {
    /// The files of the folder with their newest runs.
    Read,
    Open(RunId),
}

pub struct Work {
    orders: UnboundedSender<Order>,
    thread: JoinHandle<()>,
}

/// How often to look whether something else, such as an agent, has saved a run.
const LOOK_EVERY: Duration = Duration::from_secs(5);

/// What every order needs.
struct Shop {
    folder: PathBuf,
    user: Arc<UserSettings>,
    events: Sender<Event>,
    /// Ends the reading that is still going on when the app ends.
    end: CancellationToken,
}

impl Work {
    pub fn start(
        folder: PathBuf,
        user: UserSettings,
        events: Sender<Event>,
    ) -> Result<Work, String> {
        let (orders, inbox) = unbounded_channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("cannot start the runtime: {error}"))?;
        let shop = Shop {
            folder,
            user: Arc::new(user),
            events,
            end: CancellationToken::new(),
        };
        let thread = std::thread::Builder::new()
            .name("work".into())
            .spawn(move || {
                runtime.block_on(shop.run(inbox));
                // Reading that still goes on must not hold up the end.
                runtime.shutdown_background();
            })
            .map_err(|error| format!("cannot start the work: {error}"))?;
        Ok(Work { orders, thread })
    }

    pub fn send(&self, order: Order) {
        // Only without the thread, and then the app is about to end.
        let _ = self.orders.send(order);
    }

    /// Waits until everything has ended.
    pub fn finish(self) {
        drop(self.orders);
        let _ = self.thread.join();
    }
}

impl Shop {
    /// Until the screen drops its end.
    async fn run(self, mut inbox: UnboundedReceiver<Order>) {
        self.listen();
        let mut look = tokio::time::interval(LOOK_EVERY);
        let mut seen = runs::changed_at();
        loop {
            let order = tokio::select! {
                order = inbox.recv() => order,
                _ = look.tick() => {
                    let now = runs::changed_at();
                    if now != std::mem::replace(&mut seen, now) {
                        let _ = self.events.send(Event::NewRuns);
                    }
                    continue;
                }
            };
            match order {
                None => break,
                Some(Order::Read) => {
                    let (folder, end) = (self.folder.clone(), self.end.clone());
                    let lost = Listing {
                        error: Some("Reading this folder stopped unexpectedly.".into()),
                        ..Listing::default()
                    };
                    self.read(Event::Listed(lost), move |user| {
                        Event::Listed(read_listing(&folder, user, &end))
                    });
                }
                Some(Order::Open(run)) => {
                    let lost = Err("Reading this run stopped unexpectedly.".into());
                    self.read(Event::Opened(run.clone(), lost), move |user| {
                        let detail = read_detail(&run, user);
                        Event::Opened(run, detail)
                    });
                }
            }
        }
        self.end.cancel();
    }

    /// Reads beside everything else, and always gives an answer: `lost` after a panic.
    fn read(&self, lost: Event, work: impl FnOnce(&UserSettings) -> Event + Send + 'static) {
        let (user, events) = (Arc::clone(&self.user), self.events.clone());
        let reading = tokio::task::spawn_blocking(move || work(&user));
        tokio::spawn(async move {
            // Without the screen nobody waits for it.
            let _ = events.send(reading.await.unwrap_or(lost));
        });
    }

    /// Signals end or stop the app the same way as the keys do. A listener that cannot be made
    /// leaves the signal as it was.
    fn listen(&self) {
        let leave = [
            SignalKind::interrupt(),
            SignalKind::terminate(),
            SignalKind::hangup(),
        ];
        let sleep = SignalKind::from_raw(libc::SIGTSTP);
        for kind in leave.into_iter().chain([sleep]) {
            let Ok(mut signals) = signal(kind) else {
                continue;
            };
            let events = self.events.clone();
            tokio::spawn(async move {
                while signals.recv().await.is_some() {
                    let event = if kind == sleep {
                        Event::Sleep
                    } else {
                        Event::Leave
                    };
                    if events.send(event).is_err() {
                        return;
                    }
                }
            });
        }
    }
}
