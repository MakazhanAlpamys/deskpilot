//! Owns the single `deskpilot_core::Desk` on a dedicated OS thread.
//!
//! `Desk` holds Windows COM objects (UI Automation) that belong to the thread
//! that created them, so it is built and used only on the worker thread. The
//! async server reaches it through [`DeskWorker::call`].

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::thread;

use anyhow::{Result, anyhow};
use deskpilot_core::{Desk, Target};

type Job = Box<dyn FnOnce(&mut Desk) + Send>;

/// Cheap handle to the desk thread. Clones share the same thread.
#[derive(Clone)]
pub struct DeskWorker {
    jobs: mpsc::Sender<Job>,
}

impl DeskWorker {
    /// Start the worker thread, create the `Desk` on it and apply `target`.
    pub fn spawn(target: Option<Target>, allow_physical: bool) -> Result<Self> {
        let (jobs, job_rx) = mpsc::channel::<Job>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        thread::Builder::new()
            .name("deskpilot-desk".into())
            .spawn(move || {
                let mut desk = match Desk::new() {
                    Ok(desk) => desk,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("{e:#}")));
                        return;
                    }
                };
                desk.target = target;
                desk.allow_physical = allow_physical;
                let _ = ready_tx.send(Ok(()));
                for job in job_rx {
                    job(&mut desk);
                }
            })?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self { jobs }),
            Ok(Err(msg)) => Err(anyhow!("failed to initialise deskpilot-core: {msg}")),
            Err(_) => Err(anyhow!("desk worker thread exited during startup")),
        }
    }

    /// Run `f` on the worker thread against the `Desk` and await its result.
    /// A panic inside deskpilot-core is turned into an error instead of
    /// killing the worker thread.
    pub async fn call<R, F>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Desk) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move |desk| {
            if reply_tx.is_closed() {
                return;
            }
            let out = catch_unwind(AssertUnwindSafe(|| f(desk))).unwrap_or_else(|payload| {
                Err(anyhow!(
                    "deskpilot-core panicked: {}",
                    panic_text(&*payload)
                ))
            });
            let _ = reply_tx.send(out);
        });
        self.jobs
            .send(job)
            .map_err(|_| anyhow!("desk worker is not running"))?;
        reply_rx
            .await
            .map_err(|_| anyhow!("desk worker stopped before replying"))?
    }
}

fn panic_text(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown panic")
}
