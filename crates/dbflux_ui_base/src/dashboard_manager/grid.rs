//! The 12-column grid, and moving a dashboard stored for a narrower one onto it.

use super::DashboardPanel;

/// Grid column count for every dashboard.
pub const DASHBOARD_GRID_COLUMNS: u32 = 12;

/// Rescale a panel written against a `K`-column grid onto the canonical 12-column
/// grid. Returns the new `(grid_column, grid_width)`, which stays on the grid. `K = 0`
/// is treated as `K = 1` to avoid division-by-zero.
pub fn rescale_panel_to_12_cols(
    grid_column: u32,
    grid_width: u32,
    legacy_grid_columns: u32,
) -> (u32, u32) {
    let k = legacy_grid_columns.max(1);

    if k >= DASHBOARD_GRID_COLUMNS {
        return (grid_column.min(11), grid_width.clamp(1, 12));
    }

    let factor = DASHBOARD_GRID_COLUMNS / k;
    let new_column = grid_column.saturating_mul(factor).min(11);
    let new_width = grid_width
        .saturating_mul(factor)
        .clamp(1, DASHBOARD_GRID_COLUMNS - new_column);
    (new_column, new_width)
}

/// Rows of a `K`-column dashboard as they should be on the 12-column grid. A row wider
/// than `K` or starting past it can't have been placed on that grid: earlier versions
/// rescaled on every open, so the dashboard has been rescaled already and all of its rows
/// stay as they are. A row that only overruns the edge can come from `K` columns, where
/// a resize limits the width alone, so it scales. A layout rescaled once that still fits
/// inside `K`, possible at 4 or 6 columns, can't be told apart and scales once more:
/// that stays on the grid without overlaps, unlike leaving a real `K`-column layout narrow.
///
/// Rows of a dashboard already on 12 columns are returned as they are.
pub(super) fn on_12_columns(
    mut panels: Vec<DashboardPanel>,
    legacy_grid_columns: u32,
) -> Vec<DashboardPanel> {
    let k = legacy_grid_columns.max(1);
    let already_on_12_columns = k >= DASHBOARD_GRID_COLUMNS
        || panels
            .iter()
            .any(|p| p.grid_width > k || p.grid_column >= k);

    if !already_on_12_columns {
        for panel in &mut panels {
            (panel.grid_column, panel.grid_width) =
                rescale_panel_to_12_cols(panel.grid_column, panel.grid_width, k);
        }
    }

    panels
}
