use aeris_desktop::chart_chrome;

/// One addable row of the indicator menu. Rendering, arrow keys, Enter and scrolling all index
/// the same list: the starred rows first, then the user scripts, then the
/// matching native indicators.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::desktop) enum IndicatorMenuEntry {
    Indicator(&'static chart_chrome::IndicatorSpec),
    UserScript {
        identifier: String,
        name: String,
        favorite: bool,
    },
}

/// The indicator menu's groups in display order; each non-empty one has a heading.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(in crate::desktop) enum IndicatorMenuGroup {
    Favorites,
    UserScripts,
    Indicators,
}

impl IndicatorMenuEntry {
    pub(in crate::desktop) fn label(&self) -> &str {
        match self {
            Self::Indicator(spec) => spec.label,
            Self::UserScript { name, .. } => name.as_str(),
        }
    }

    /// The static identifier the chart chrome stars built-in rows under (`None` for user scripts).
    pub(in crate::desktop) const fn static_favorite_identifier(&self) -> Option<&'static str> {
        match self {
            Self::Indicator(spec) => Some(spec.kind.identifier()),
            Self::UserScript { .. } => None,
        }
    }

    pub(in crate::desktop) fn group(
        &self,
        favorites: chart_chrome::IndicatorFavorites,
    ) -> IndicatorMenuGroup {
        match self {
            Self::UserScript { favorite: true, .. } => IndicatorMenuGroup::Favorites,
            Self::UserScript {
                favorite: false, ..
            } => IndicatorMenuGroup::UserScripts,
            _ if self
                .static_favorite_identifier()
                .is_some_and(|id| favorites.contains(id)) =>
            {
                IndicatorMenuGroup::Favorites
            }
            _ => IndicatorMenuGroup::Indicators,
        }
    }
}

/// Scroll-body child of a menu entry. Each non-empty group is preceded by its heading.
pub(in crate::desktop) fn indicator_menu_scroll_item(
    entries: &[IndicatorMenuEntry],
    favorites: chart_chrome::IndicatorFavorites,
    selection: usize,
) -> Option<usize> {
    let group = entries.get(selection)?.group(favorites);
    let mut groups = entries
        .iter()
        .map(|entry| entry.group(favorites))
        .filter(|candidate| *candidate <= group)
        .collect::<Vec<_>>();
    groups.dedup();
    Some(selection + groups.len())
}
