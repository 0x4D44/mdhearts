//! Runs bot jobs off the UI thread so the table never freezes while a bot thinks.
//!
//! * Native: one short-lived thread per job; panics are caught and reported.
//! * Web: a module Web Worker running this same wasm binary (see `worker.js`). If the
//!   worker cannot start or dies, jobs fall back to running inline one per frame.
//!
//! Results carry the [`Ticket`] of the position they were computed for; the app drops
//! results whose ticket no longer matches (after undo or new game).

use hearts_game::{BotJob, BotReply, Purpose, Ticket};

/// A finished job.
#[derive(Debug, Clone)]
pub enum Outcome {
    Reply(BotReply),
    Failed {
        ticket: Ticket,
        purpose: Purpose,
        error: String,
    },
}

/// Message format from the web worker.
#[cfg(target_arch = "wasm32")]
type WireResult = Result<BotReply, (Ticket, Purpose, String)>;

#[cfg(not(target_arch = "wasm32"))]
pub use native::Thinker;
#[cfg(target_arch = "wasm32")]
pub use web::{Thinker, run_worker};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::mpsc::{Receiver, Sender, channel};

    #[derive(Debug)]
    pub struct Thinker {
        ctx: eframe::egui::Context,
        tx: Sender<Outcome>,
        rx: Receiver<Outcome>,
        running: usize,
    }

    impl Thinker {
        pub fn new(ctx: &eframe::egui::Context) -> Thinker {
            let (tx, rx) = channel();
            Thinker {
                ctx: ctx.clone(),
                tx,
                rx,
                running: 0,
            }
        }

        pub fn submit(&mut self, job: BotJob) {
            let tx = self.tx.clone();
            let ctx = self.ctx.clone();
            let (ticket, purpose) = (job.ticket, job.purpose);
            self.running += 1;
            let spawned = std::thread::Builder::new()
                .name("mdhearts-bot".into())
                .spawn(move || {
                    let outcome = match catch_unwind(AssertUnwindSafe(|| job.run())) {
                        Ok(Ok(reply)) => Outcome::Reply(reply),
                        Ok(Err(e)) => Outcome::Failed {
                            ticket,
                            purpose,
                            error: e.to_string(),
                        },
                        Err(_) => Outcome::Failed {
                            ticket,
                            purpose,
                            error: "the bot crashed".into(),
                        },
                    };
                    let _ = tx.send(outcome);
                    ctx.request_repaint();
                });
            if let Err(e) = spawned {
                let _ = self.tx.send(Outcome::Failed {
                    ticket,
                    purpose,
                    error: e.to_string(),
                });
            }
        }

        pub fn poll(&mut self) -> Vec<Outcome> {
            let out: Vec<Outcome> = self.rx.try_iter().collect();
            self.running = self.running.saturating_sub(out.len());
            out
        }

        pub fn is_busy(&self) -> bool {
            self.running > 0
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use web_sys::{DedicatedWorkerGlobalScope, MessageEvent, Worker, WorkerOptions, WorkerType};

    #[derive(Debug, Default)]
    struct Inbox {
        ready: bool,
        dead: bool,
        messages: Vec<String>,
    }

    struct WebWorker {
        worker: Worker,
        inbox: Rc<RefCell<Inbox>>,
        waiting: Vec<String>,
        started_ms: f64,
        _on_message: Closure<dyn FnMut(MessageEvent)>,
        _on_error: Closure<dyn FnMut(web_sys::Event)>,
    }

    impl WebWorker {
        fn spawn(ctx: &eframe::egui::Context) -> Option<WebWorker> {
            let opts = WorkerOptions::new();
            opts.set_type(WorkerType::Module);
            let worker = Worker::new_with_options("./worker.js", &opts).ok()?;
            let inbox = Rc::new(RefCell::new(Inbox::default()));
            let (inbox_m, ctx_m) = (inbox.clone(), ctx.clone());
            let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
                if let Some(text) = e.data().as_string() {
                    let mut inbox = inbox_m.borrow_mut();
                    if text == "ready" {
                        inbox.ready = true;
                    } else {
                        inbox.messages.push(text);
                    }
                }
                ctx_m.request_repaint();
            });
            let (inbox_e, ctx_e) = (inbox.clone(), ctx.clone());
            let on_error = Closure::<dyn FnMut(web_sys::Event)>::new(move |_e: web_sys::Event| {
                log::warn!("bot worker failed; thinking on the main thread instead");
                inbox_e.borrow_mut().dead = true;
                ctx_e.request_repaint();
            });
            worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
            worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));
            Some(WebWorker {
                worker,
                inbox,
                waiting: Vec::new(),
                started_ms: js_sys::Date::now(),
                _on_message: on_message,
                _on_error: on_error,
            })
        }

        fn is_dead(&self) -> bool {
            let inbox = self.inbox.borrow();
            inbox.dead || (!inbox.ready && js_sys::Date::now() - self.started_ms > 8000.0)
        }

        fn send(&mut self, json: String) {
            if self.inbox.borrow().ready {
                let _ = self.worker.post_message(&JsValue::from_str(&json));
            } else {
                self.waiting.push(json);
            }
        }

        fn flush(&mut self) {
            if self.inbox.borrow().ready {
                for json in self.waiting.drain(..) {
                    let _ = self.worker.post_message(&JsValue::from_str(&json));
                }
            }
        }
    }

    pub struct Thinker {
        worker: Option<WebWorker>,
        in_flight: Vec<(Ticket, Purpose)>,
        inline: Vec<BotJob>,
    }

    impl std::fmt::Debug for Thinker {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Thinker")
                .field("worker", &self.worker.is_some())
                .finish()
        }
    }

    impl Thinker {
        pub fn new(ctx: &eframe::egui::Context) -> Thinker {
            Thinker {
                worker: WebWorker::spawn(ctx),
                in_flight: Vec::new(),
                inline: Vec::new(),
            }
        }

        pub fn submit(&mut self, job: BotJob) {
            match &mut self.worker {
                Some(w) => {
                    self.in_flight.push((job.ticket, job.purpose));
                    w.send(job.to_json());
                }
                None => self.inline.push(job),
            }
        }

        pub fn poll(&mut self) -> Vec<Outcome> {
            let mut out = Vec::new();
            if let Some(w) = &mut self.worker {
                w.flush();
                let messages = std::mem::take(&mut w.inbox.borrow_mut().messages);
                for m in messages {
                    let outcome = match serde_json::from_str::<WireResult>(&m) {
                        Ok(Ok(reply)) => Outcome::Reply(reply),
                        Ok(Err((ticket, purpose, error))) => Outcome::Failed {
                            ticket,
                            purpose,
                            error,
                        },
                        Err(e) => {
                            log::warn!("bad worker message: {e}");
                            continue;
                        }
                    };
                    let key = match &outcome {
                        Outcome::Reply(r) => (r.ticket, r.purpose),
                        Outcome::Failed {
                            ticket, purpose, ..
                        } => (*ticket, *purpose),
                    };
                    if let Some(i) = self.in_flight.iter().position(|k| *k == key) {
                        self.in_flight.remove(i);
                    }
                    out.push(outcome);
                }
                if w.is_dead() {
                    self.worker = None;
                    for (ticket, purpose) in self.in_flight.drain(..) {
                        out.push(Outcome::Failed {
                            ticket,
                            purpose,
                            error: "worker stopped".into(),
                        });
                    }
                }
            }
            // Inline fallback: one job per frame so the UI keeps drawing between jobs.
            if !self.inline.is_empty() {
                let job = self.inline.remove(0);
                out.push(match job.run() {
                    Ok(reply) => Outcome::Reply(reply),
                    Err(e) => Outcome::Failed {
                        ticket: job.ticket,
                        purpose: job.purpose,
                        error: e.to_string(),
                    },
                });
            }
            out
        }

        pub fn is_busy(&self) -> bool {
            !self.in_flight.is_empty() || !self.inline.is_empty()
        }
    }

    /// Entry point inside the web worker: answer jobs posted by the page.
    pub fn run_worker() {
        let scope: DedicatedWorkerGlobalScope = js_sys::global().unchecked_into();
        let reply_scope = scope.clone();
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
            let Some(text) = e.data().as_string() else {
                return;
            };
            let wire: WireResult = match BotJob::from_json(&text) {
                Ok(job) => job
                    .run()
                    .map_err(|err| (job.ticket, job.purpose, err.to_string())),
                Err(err) => {
                    log::warn!("bad job: {err}");
                    return;
                }
            };
            if let Ok(json) = serde_json::to_string(&wire) {
                let _ = reply_scope.post_message(&JsValue::from_str(&json));
            }
        });
        scope.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        on_message.forget();
        let _ = scope.post_message(&JsValue::from_str("ready"));
    }
}
