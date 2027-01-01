#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use sharpcut_engine::export::ExportExecutor;
use sharpcut_engine::export::run::MediaExecutor;
use sharpcut_engine::export::types::{ExportPlan, ExportProgress, ExportReport};
use sharpcut_engine::job::JobCtx;
use sharpcut_engine::jobs::Protected;

#[derive(Clone, Default)]
pub struct Gate(Arc<Flags>);

#[derive(Default)]
struct Flags {
    open: AtomicBool,
    reached: AtomicBool,
    output: usize,
}

impl Gate {
    /// Stops while this output is written; the default is the first.
    pub fn at_output(output: usize) -> Gate {
        Gate(Arc::new(Flags {
            output,
            ..Flags::default()
        }))
    }

    /// For a test hook: stops there until `open`.
    pub fn hold(&self) {
        self.0.reached.store(true, Ordering::SeqCst);
        let until = Instant::now() + Duration::from_secs(30);
        while !self.0.open.load(Ordering::SeqCst) && Instant::now() < until {
            thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn open(&self) {
        self.0.open.store(true, Ordering::SeqCst);
    }

    pub fn wait_reached(&self) {
        let until = Instant::now() + Duration::from_secs(30);
        while !self.0.reached.load(Ordering::SeqCst) {
            assert!(Instant::now() < until, "the job did not get going");
            thread::sleep(Duration::from_millis(2));
        }
    }
}

impl ExportExecutor for Gate {
    fn run(&self, plan: &ExportPlan, ctx: &JobCtx<ExportProgress>) -> ExportReport {
        self.run_protected(plan, ctx, &Protected::default())
    }

    fn run_protected(
        &self,
        plan: &ExportPlan,
        ctx: &JobCtx<ExportProgress>,
        protected: &Protected,
    ) -> ExportReport {
        let (flags, token, calls) = (self.0.clone(), ctx.token(), AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        thread::scope(|s| {
            s.spawn(move || rx.into_iter().for_each(|p| ctx.progress_now(p)));
            let inner = JobCtx::new(
                ctx.token(),
                Box::new(move |p: ExportProgress| {
                    let here = p.output == flags.output;
                    let _ = tx.send(p);
                    // The first report comes before the part file exists.
                    if here && calls.fetch_add(1, Ordering::SeqCst) == 1 {
                        flags.reached.store(true, Ordering::SeqCst);
                        while !flags.open.load(Ordering::SeqCst) && !token.is_cancelled() {
                            thread::sleep(Duration::from_millis(2));
                        }
                    }
                }),
            );
            let report = MediaExecutor.run_protected(plan, &inner, protected);
            drop(inner);
            report
        })
    }
}
