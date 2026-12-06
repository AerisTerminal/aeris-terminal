//! The chart's one undo history. Aeris Charts records drawings and its own indicators itself;
//! this module follows every undo and redo step into product state and forwards edits the
//! desktop recorded back to it.

use super::{AerisChartView, ChartHostEvent, Context, VolumeIndicator};
use aeris_charts_engine::{ChartHistoryChange, HostEditId};
use std::any::Any;

/// Volume settings kept for removed volume indicators the history can bring back, newest last.
/// Matches the engine's bound on recorded edits, so every reachable removal keeps its settings.
const RETIRED_VOLUME_LIMIT: usize = 100;

impl AerisChartView {
    /// Whether the chart has an edit to undo: a drawing, an indicator or a host-recorded edit.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.engine.can_undo()
    }

    /// Whether the chart has an undone edit to redo.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.engine.can_redo()
    }

    /// Undoes the chart's newest edit, whichever owner made it. An in-flight gesture is settled
    /// first; the armed toolbar tool stays armed.
    pub fn undo(&mut self, cx: &mut Context<Self>) -> bool {
        self.step_history(true, cx)
    }

    /// Redoes the chart's newest undone edit.
    pub fn redo(&mut self, cx: &mut Context<Self>) -> bool {
        self.step_history(false, cx)
    }

    /// Makes every edit recorded until [`Self::end_history_group`] one undo step, such as a
    /// host action that removes runtime studies and chart indicators together.
    pub fn begin_history_group(&mut self) {
        self.engine.begin_history_group();
    }

    /// Closes the group [`Self::begin_history_group`] opened.
    pub fn end_history_group(&mut self) {
        self.engine.end_history_group();
    }

    /// Records an edit to a host-owned object as one step of this chart's history. Undo and redo
    /// of it arrive as [`ChartHostEvent::HostEdit`]; the host reverses or reapplies the edit from
    /// the recorded value without recording it again.
    pub fn record_host_edit<T: Any + Send>(&mut self, edit: T) {
        self.engine.record_host_edit(Box::new(edit));
    }

    /// A host edit still in the history, when it holds a `T`.
    #[must_use]
    pub fn host_edit<T: Any>(&self, edit: HostEditId) -> Option<&T> {
        self.engine.host_edit(edit)?.downcast_ref()
    }

    /// A host edit still in the history, for a host that must update it (for example with the
    /// identities recreated objects received).
    pub fn host_edit_mut<T: Any>(&mut self, edit: HostEditId) -> Option<&mut T> {
        self.engine.host_edit_mut(edit)?.downcast_mut()
    }

    fn step_history(&mut self, undo: bool, cx: &mut Context<Self>) -> bool {
        let stepped = self.apply_history_step(undo);
        if stepped {
            self.after_input(cx);
        }
        stepped
    }

    /// Steps the engine's history; the product follows it when the queued input events are
    /// processed.
    pub(super) fn apply_history_step(&mut self, undo: bool) -> bool {
        let _ = self.finish_text_edit();
        self.engine.input_cancel();
        let stepped = if undo {
            self.engine.undo()
        } else {
            self.engine.redo()
        };
        if stepped {
            self.invalidate_series_frame();
        }
        stepped
    }

    /// Brings product state to an undo or redo step and returns the host requests it raised.
    pub(super) fn follow_history_changes(&mut self) -> Vec<ChartHostEvent> {
        let mut host_events = Vec::new();
        for change in self.engine.take_history_changes() {
            match change {
                ChartHistoryChange::IndicatorRestored { previous, binding } => {
                    self.restore_retired_volume(previous, binding);
                }
                ChartHistoryChange::IndicatorRemoved(binding) => self.retire_volume(binding),
                ChartHistoryChange::VolumeProfileRestored { id, .. } => {
                    self.volume_profile = Some(id);
                }
                ChartHistoryChange::VolumeProfileRemoved(id) => self.volume_profile_removed(id),
                ChartHistoryChange::HostEditUndone(edit) => {
                    host_events.push(ChartHostEvent::HostEdit { edit, undo: true });
                }
                ChartHistoryChange::HostEditRedone(edit) => {
                    host_events.push(ChartHostEvent::HostEdit { edit, undo: false });
                }
            }
        }
        self.invalidate_series_layout();
        self.mark_user_state_changed();
        host_events
    }

    /// Forgets the volume indicator drawn by `binding`, keeping its settings for the history.
    pub(super) fn retire_volume(&mut self, binding: u32) {
        if self
            .volume
            .as_ref()
            .is_none_or(|volume| volume.columns != binding)
        {
            return;
        }
        if let Some(volume) = self.volume.take() {
            if self.retired_volumes.len() == RETIRED_VOLUME_LIMIT {
                self.retired_volumes.pop_front();
            }
            self.retired_volumes
                .push_back((volume.columns, volume.settings));
        }
    }

    /// Adopts a binding the history brought back as the volume indicator when it was one.
    fn restore_retired_volume(&mut self, previous: u32, binding: u32) {
        let Some(index) = self
            .retired_volumes
            .iter()
            .position(|(retired, _)| *retired == previous)
        else {
            return;
        };
        let Some((_, settings)) = self.retired_volumes.remove(index) else {
            return;
        };
        let average = self
            .engine
            .indicator_bindings()
            .into_iter()
            .find(|info| info.binding_id == binding)
            .and_then(|info| info.outputs.get(1).copied());
        if let Some(average) = average {
            self.volume = Some(VolumeIndicator {
                columns: binding,
                average,
                settings,
            });
        }
    }

    /// Forgets the volume profile the chart or its history removed.
    pub(super) fn volume_profile_removed(&mut self, id: aeris_charts_engine::NativePrimitiveId) {
        if self.volume_profile == Some(id) {
            self.volume_profile = None;
        }
    }

    /// Forgets every recorded edit after the chart was recreated from saved state.
    pub(super) fn clear_history(&mut self) {
        self.engine.clear_history();
        self.retired_volumes.clear();
    }
}
