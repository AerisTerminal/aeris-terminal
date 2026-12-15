//! Bounded native calculation isolation. One worker per study runtime, one job
//! in flight. A deadline opens the circuit until the abandoned calculation
//! finishes: no replacement worker or queued backlog is created, and a late
//! result cannot commit state or publications.
use aeris_market_data::{OrderBook, TopOfBookQuote};
use std::collections::VecDeque;

use super::{
    AssertUnwindSafe, DynamicStudyCalculate, NativeStudyCalculate, NativeStudyCalculation,
    NativeStudyState, ResolvedStudyInput, StudyAlertEvent, StudyChartContext, StudyDepthView,
    StudyDirtyRange, StudyExecutionContext, StudyExecutionMeta, StudyLiveMarketData,
    StudyOpenInterestSample, StudyOutputBuffer, StudyOutputTimeline, StudyQuoteView,
    StudySceneState, StudySettings, StudyStyleOverlay, StudyTradeWindow, StudyVenueLiquidations,
    bounded_execution_detail, catch_unwind,
};
use crate::RetainedMarketTrade;
use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use web_time::Instant;

const CALCULATION_DEADLINE: Duration = Duration::from_millis(500);
pub(super) const BUSY_DETAIL: &str =
    "study worker is still finishing a calculation that missed its deadline";
pub(super) struct ExecutionOutput {
    pub(super) outputs: Vec<StudyOutputBuffer>,
    pub(super) style_overlay: StudyStyleOverlay,
    pub(super) scene: StudySceneState,
    pub(super) alerts: Vec<StudyAlertEvent>,
    pub(super) state: Option<NativeStudyState>,
    pub(super) intrabar_state: Option<NativeStudyState>,
}
type Output = Result<ExecutionOutput, String>;

struct TradeSnapshot {
    trades: VecDeque<RetainedMarketTrade>,
    session_generation: u64,
    source_watermark: u64,
    price_scale: u8,
    quantity_scale: u8,
}

struct LiveInput {
    quote: Option<(TopOfBookQuote, u8, u8)>,
    trades: Option<TradeSnapshot>,
    depth: Option<(OrderBook, u8, u8)>,
    open_interest: Vec<StudyOpenInterestSample>,
    liquidations: Vec<StudyVenueLiquidations>,
}

impl LiveInput {
    fn snapshot(value: &StudyLiveMarketData<'_>) -> Self {
        Self {
            quote: value
                .quote
                .map(|q| (q.quote.clone(), q.price_scale, q.quantity_scale)),
            trades: value.trades.map(|window| TradeSnapshot {
                trades: window.trades.clone(),
                session_generation: window.session_generation,
                source_watermark: window.source_watermark,
                price_scale: window.price_scale,
                quantity_scale: window.quantity_scale,
            }),
            depth: value
                .depth
                .map(|d| (d.book.clone(), d.price_scale, d.quantity_scale)),
            open_interest: value.open_interest.to_vec(),
            liquidations: value.liquidations.to_vec(),
        }
    }
    fn view(&self) -> StudyLiveMarketData<'_> {
        StudyLiveMarketData {
            instrument_meta: None,
            quote: self
                .quote
                .as_ref()
                .map(|(q, p, s)| StudyQuoteView::new(q, *p, *s)),
            trades: self.trades.as_ref().map(|window| {
                StudyTradeWindow::new(
                    &window.trades,
                    window.session_generation,
                    window.source_watermark,
                    window.price_scale,
                    window.quantity_scale,
                )
            }),
            depth: self
                .depth
                .as_ref()
                .map(|(d, p, s)| StudyDepthView::new(d, *p, *s)),
            open_interest: &self.open_interest,
            liquidations: &self.liquidations,
        }
    }
}

struct Job {
    settings: StudySettings,
    inputs: Vec<ResolvedStudyInput>,
    live: Vec<Option<LiveInput>>,
    timeline: StudyOutputTimeline,
    dirty: StudyDirtyRange,
    meta: StudyExecutionMeta,
    chart_context: StudyChartContext,
    calculate: NativeStudyCalculate,
    dynamic_calculate: Option<DynamicStudyCalculate>,
    outputs: Vec<StudyOutputBuffer>,
    style_overlay: StudyStyleOverlay,
    scene: StudySceneState,
    state: Option<NativeStudyState>,
    intrabar_state: Option<NativeStudyState>,
    reply: mpsc::SyncSender<Output>,
}

pub(super) struct Executor {
    #[cfg(not(target_family = "wasm"))]
    jobs: mpsc::SyncSender<Job>,
    submitted: Cell<u64>,
    finished: Arc<AtomicU64>,
    turn_remaining: Cell<Option<Duration>>,
    #[cfg(test)]
    wait_for_test_calculation: Cell<bool>,
}

impl Executor {
    #[cfg(target_family = "wasm")]
    pub(super) fn start() -> crate::market_service::MarketOpResult<Self> {
        Ok(Self {
            submitted: Cell::new(0),
            finished: Arc::new(AtomicU64::new(0)),
            turn_remaining: Cell::new(None),
            #[cfg(test)]
            wait_for_test_calculation: Cell::new(true),
        })
    }

    #[cfg(not(target_family = "wasm"))]
    pub(super) fn start() -> crate::market_service::MarketOpResult<Self> {
        let (jobs, receiver) = mpsc::sync_channel::<Job>(1);
        let finished = Arc::new(AtomicU64::new(0));
        let worker_finished = Arc::clone(&finished);
        thread::Builder::new()
            .name("aeris-study-calculation".into())
            .stack_size(4 * 1024 * 1024)
            .spawn(move || {
                while let Ok(mut job) = receiver.recv() {
                    let live = job
                        .live
                        .iter()
                        .map(|value| value.as_ref().map(LiveInput::view))
                        .collect::<Vec<_>>();
                    let mut alerts = Vec::new();
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        let mut context = StudyExecutionContext {
                            settings: &job.settings,
                            inputs: &job.inputs,
                            live_inputs: &live,
                            timeline: &job.timeline,
                            dirty: job.dirty,
                            meta: job.meta,
                            chart_context: job.chart_context,
                            outputs: &mut job.outputs,
                            style_overlay: &mut job.style_overlay,
                            scene: &mut job.scene,
                            alerts: &mut alerts,
                            state: job.state.as_mut(),
                            intrabar_state: job.intrabar_state.as_mut(),
                        };
                        if let Some(dynamic) = job.dynamic_calculate.as_ref() {
                            dynamic(&mut context)
                        } else {
                            (job.calculate)(&mut context)
                        }
                    }));
                    let result = match result {
                        Ok(Ok(())) => Ok(ExecutionOutput {
                            outputs: job.outputs,
                            style_overlay: job.style_overlay,
                            scene: job.scene,
                            alerts,
                            state: job.state,
                            intrabar_state: job.intrabar_state,
                        }),
                        Ok(Err(detail)) => Err(bounded_execution_detail(detail)),
                        Err(_) => Err("native study panicked".into()),
                    };
                    worker_finished.fetch_add(1, Ordering::Release);
                    let _ = job.reply.try_send(result);
                }
            })
            .map_err(|error| format!("study worker start failed: {error}"))?;
        Ok(Self {
            jobs,
            submitted: Cell::new(0),
            finished,
            turn_remaining: Cell::new(None),
            #[cfg(test)]
            wait_for_test_calculation: Cell::new(true),
        })
    }

    pub(super) fn begin_turn(&self) {
        self.turn_remaining.set(Some(CALCULATION_DEADLINE));
    }

    #[cfg(test)]
    pub(super) fn enforce_deadline_in_test(&self) {
        self.wait_for_test_calculation.set(false);
    }

    /// Whether the worker is still running a calculation abandoned at its deadline.
    pub(super) fn is_busy(&self) -> bool {
        self.finished.load(Ordering::Acquire) != self.submitted.get()
    }

    #[cfg(target_family = "wasm")]
    pub(super) fn calculate(
        &self,
        calculation: &NativeStudyCalculation<'_>,
        mut outputs: Vec<StudyOutputBuffer>,
        mut style_overlay: StudyStyleOverlay,
        mut scene: StudySceneState,
        states: (Option<NativeStudyState>, Option<NativeStudyState>),
    ) -> Output {
        if self.is_busy() {
            return Err(BUSY_DETAIL.into());
        }
        let remaining = self.turn_remaining.get().unwrap_or(CALCULATION_DEADLINE);
        if remaining.is_zero() {
            return Err("study calculation deferred: coordinator turn budget exhausted".into());
        }
        let started = Instant::now();
        let (mut state, mut intrabar_state) = states;
        let mut alerts = Vec::new();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut context = StudyExecutionContext {
                settings: calculation.settings,
                inputs: calculation.inputs,
                live_inputs: calculation.live_inputs,
                timeline: &calculation.timeline,
                dirty: calculation.dirty,
                meta: calculation.meta,
                chart_context: calculation.chart_context,
                outputs: &mut outputs,
                style_overlay: &mut style_overlay,
                scene: &mut scene,
                alerts: &mut alerts,
                state: state.as_mut(),
                intrabar_state: intrabar_state.as_mut(),
            };
            if let Some(dynamic) = calculation.program.dynamic_calculate.as_ref() {
                dynamic(&mut context)
            } else {
                (calculation.program.calculate)(&mut context)
            }
        }));
        if self.turn_remaining.get().is_some() {
            self.turn_remaining
                .set(Some(remaining.saturating_sub(started.elapsed())));
        }
        match result {
            Ok(Ok(())) => Ok(ExecutionOutput {
                outputs,
                style_overlay,
                scene,
                alerts,
                state,
                intrabar_state,
            }),
            Ok(Err(detail)) => Err(bounded_execution_detail(detail)),
            Err(_) => Err("native study panicked".into()),
        }
    }

    #[cfg(not(target_family = "wasm"))]
    pub(super) fn calculate(
        &self,
        calculation: &NativeStudyCalculation<'_>,
        outputs: Vec<StudyOutputBuffer>,
        style_overlay: StudyStyleOverlay,
        scene: StudySceneState,
        states: (Option<NativeStudyState>, Option<NativeStudyState>),
    ) -> Output {
        if self.is_busy() {
            return Err(BUSY_DETAIL.into());
        }
        let remaining = self.turn_remaining.get().unwrap_or(CALCULATION_DEADLINE);
        if remaining.is_zero() {
            return Err("study calculation deferred: coordinator turn budget exhausted".into());
        }
        let started = Instant::now();
        let (reply, response) = mpsc::sync_channel(1);
        let job = Job {
            settings: calculation.settings.clone(),
            inputs: calculation.inputs.to_vec(),
            live: calculation
                .live_inputs
                .iter()
                .map(|value| value.map(|v| LiveInput::snapshot(&v)))
                .collect(),
            timeline: calculation.timeline.clone(),
            dirty: calculation.dirty,
            meta: calculation.meta,
            chart_context: calculation.chart_context,
            calculate: calculation.program.calculate,
            dynamic_calculate: calculation.program.dynamic_calculate.clone(),
            outputs,
            style_overlay,
            scene,
            state: states.0,
            intrabar_state: states.1,
            reply,
        };
        self.jobs
            .try_send(job)
            .map_err(|_| "study worker unavailable".to_string())?;
        self.submitted.set(self.submitted.get().wrapping_add(1));
        #[cfg(test)]
        let result = if self.wait_for_test_calculation.get() {
            response.recv().ok()
        } else {
            response.recv_timeout(remaining).ok()
        };
        #[cfg(not(test))]
        let result = response.recv_timeout(remaining).ok();
        if self.turn_remaining.get().is_some() {
            #[cfg(test)]
            if self.wait_for_test_calculation.get() {
                self.turn_remaining.set(None);
            } else {
                self.turn_remaining
                    .set(Some(remaining.saturating_sub(started.elapsed())));
            }
            #[cfg(not(test))]
            self.turn_remaining
                .set(Some(remaining.saturating_sub(started.elapsed())));
        }
        result.unwrap_or_else(|| {
            Err("study calculation deadline exceeded; late result discarded".into())
        })
    }
}
