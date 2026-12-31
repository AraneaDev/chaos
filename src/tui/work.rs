//! The work beside the screen. One thread with one runtime for as long as the app lives, because
//! on Linux the tests end with the thread that started them.

use super::state::Event;
use crate::config::UserSettings;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// What the screen asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Order {}

pub struct Work {
    orders: UnboundedSender<Order>,
    thread: JoinHandle<()>,
}

/// What every order needs.
struct Shop {
    folder: PathBuf,
    user: UserSettings,
    events: Sender<Event>,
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
            user,
            events,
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
        while let Some(order) = inbox.recv().await {
            match order {}
        }
        let _ = (&self.folder, &self.user);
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
