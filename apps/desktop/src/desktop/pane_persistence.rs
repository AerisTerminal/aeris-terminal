//! What the pane owes the workspace document: the saved chart document and viewport a restore
//! applies to its first chart, the chart's last observed user-state revision, the viewport last
//! reported to the market worker and whether unsaved pane changes are pending.

use super::WorkspaceChartState;
use aeris_market_runtime::study::{StudyThemePalette, StudyViewportGeometry};

/// A visible chart time range in Unix nanoseconds, start then end.
type Viewport = (i64, i64);
type StudyChartContextKey = (
    Viewport,
    Option<StudyViewportGeometry>,
    Option<StudyThemePalette>,
);

#[derive(Default)]
pub(super) struct PanePersistence {
    /// The restored document, consumed by the first chart that has a covering snapshot.
    saved_chart: Option<WorkspaceChartState>,
    /// The restored time range, kept for saves until the pane switches selection.
    restored_viewport: Option<Viewport>,
    /// The viewport, pane geometry and theme the worker last accepted.
    reported_study_context: Option<StudyChartContextKey>,
    /// The viewport a save stores for this pane, as last observed.
    durable_viewport: Option<Viewport>,
    chart_user_state_revision: u64,
    dirty: bool,
}

impl PanePersistence {
    pub(super) const fn restore(
        saved_chart: Option<WorkspaceChartState>,
        restored_viewport: Option<Viewport>,
    ) -> Self {
        Self {
            saved_chart,
            restored_viewport,
            reported_study_context: None,
            durable_viewport: restored_viewport,
            chart_user_state_revision: 0,
            dirty: false,
        }
    }

    pub(super) const fn saved_chart(&self) -> Option<&WorkspaceChartState> {
        self.saved_chart.as_ref()
    }

    pub(super) const fn take_saved_chart(&mut self) -> Option<WorkspaceChartState> {
        self.saved_chart.take()
    }

    pub(super) const fn restored_viewport(&self) -> Option<Viewport> {
        self.restored_viewport
    }

    pub(super) const fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Whether a save is owed, clearing the flag.
    pub(super) const fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    /// Forgets pending changes the document already holds, such as restored layout applied
    /// back to the pane.
    pub(super) const fn discard_dirty(&mut self) {
        self.dirty = false;
    }

    #[cfg(test)]
    pub(super) const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Takes a newly installed chart's revision as the baseline, so the install itself is
    /// not a user change.
    pub(super) const fn adopt_chart_user_state(&mut self, revision: u64) {
        self.chart_user_state_revision = revision;
    }

    /// Records the chart's user-state revision; a change marks the pane dirty and is returned.
    pub(super) const fn observe_chart_user_state(&mut self, revision: u64) -> bool {
        if revision == self.chart_user_state_revision {
            return false;
        }
        self.chart_user_state_revision = revision;
        self.dirty = true;
        true
    }

    /// Records the viewport a save would store; a change marks the pane dirty and is returned.
    pub(super) fn observe_durable_viewport(&mut self, viewport: Option<Viewport>) -> bool {
        if self.durable_viewport == viewport {
            return false;
        }
        self.durable_viewport = viewport;
        self.dirty = true;
        true
    }

    /// Reports a viewport, pane geometry and theme not yet reported through `report`, which
    /// returns whether the worker accepted them; only an accepted context is remembered.
    /// Returns whether it was.
    pub(super) fn report_study_context(
        &mut self,
        viewport: Viewport,
        geometry: Option<StudyViewportGeometry>,
        theme: Option<StudyThemePalette>,
        report: impl FnOnce(Viewport, Option<StudyViewportGeometry>, Option<StudyThemePalette>) -> bool,
    ) -> bool {
        let key = (viewport, geometry, theme);
        if self.reported_study_context == Some(key) || !report(viewport, geometry, theme) {
            return false;
        }
        self.reported_study_context = Some(key);
        true
    }

    /// A new selection starts without the old viewport, except when it is
    /// explicitly restoring the same displayed binding under a new generation.
    pub(super) fn replace_selection_viewport(&mut self, viewport: Option<Viewport>) {
        self.restored_viewport = viewport;
        self.reported_study_context = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_saved_chart_is_consumed_once() {
        let mut persistence = PanePersistence::restore(Some(WorkspaceChartState::default()), None);
        assert!(persistence.saved_chart().is_some());
        assert!(persistence.take_saved_chart().is_some());
        assert!(persistence.saved_chart().is_none());
        assert!(persistence.take_saved_chart().is_none());
    }

    #[test]
    fn dirty_is_taken_once_and_can_be_discarded() {
        let mut persistence = PanePersistence::default();
        assert!(!persistence.take_dirty());
        persistence.mark_dirty();
        assert!(persistence.is_dirty());
        assert!(persistence.take_dirty());
        assert!(!persistence.take_dirty());
        persistence.mark_dirty();
        persistence.discard_dirty();
        assert!(!persistence.is_dirty());
    }

    #[test]
    fn only_a_changed_chart_user_state_marks_the_pane_dirty() {
        let mut persistence = PanePersistence::default();
        persistence.adopt_chart_user_state(4);
        assert!(!persistence.is_dirty());
        assert!(!persistence.observe_chart_user_state(4));
        assert!(!persistence.is_dirty());
        assert!(persistence.observe_chart_user_state(5));
        assert!(persistence.take_dirty());
        assert!(!persistence.observe_chart_user_state(5));
        assert!(!persistence.is_dirty());
    }

    #[test]
    fn a_study_context_is_reported_until_the_worker_accepts_it() {
        let mut persistence = PanePersistence::default();
        let mut reports = 0;
        assert!(
            !persistence.report_study_context((1, 2), None, None, |_, _, _| {
                reports += 1;
                false
            })
        );
        assert!(
            persistence.report_study_context((1, 2), None, None, |_, _, _| {
                reports += 1;
                true
            })
        );
        assert!(
            !persistence.report_study_context((1, 2), None, None, |_, _, _| {
                reports += 1;
                true
            })
        );
        assert_eq!(reports, 2);
        assert!(
            persistence
                .report_study_context((1, 3), None, None, |viewport, _, _| viewport == (1, 3))
        );
        let theme = StudyThemePalette::default();
        assert!(
            persistence.report_study_context((1, 3), None, Some(theme), |_, _, reported| {
                reported == Some(theme)
            }),
            "a theme change on the same viewport is reported again"
        );
    }

    #[test]
    fn only_a_changed_durable_viewport_marks_the_pane_dirty() {
        let mut persistence = PanePersistence::restore(None, Some((10, 20)));
        assert!(!persistence.observe_durable_viewport(Some((10, 20))));
        assert!(!persistence.is_dirty());
        assert!(persistence.observe_durable_viewport(None));
        assert!(persistence.take_dirty());
        assert!(!persistence.observe_durable_viewport(None));
        assert!(persistence.observe_durable_viewport(Some((30, 40))));
        assert!(persistence.take_dirty());
    }

    #[test]
    fn a_selection_switch_forgets_both_viewports() {
        let mut persistence = PanePersistence::restore(None, Some((10, 20)));
        assert!(persistence.report_study_context((10, 20), None, None, |_, _, _| true));
        persistence.replace_selection_viewport(None);
        assert_eq!(persistence.restored_viewport(), None);
        assert!(persistence.report_study_context((10, 20), None, None, |_, _, _| true));
    }
}
