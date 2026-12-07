//! Copy as Markdown, from the cell menu and the `ResultsCopyAsMarkdown`
//! command.

use super::DataGridPanel;
use dbflux_core::QueryResult;
use dbflux_export::ExportFormat;
use gpui::{App, Context};

impl DataGridPanel {
    /// Copies [`Self::copied_cells_result`] as the exporter's Markdown table,
    /// so the clipboard matches a Markdown export of the same cells. The
    /// export menu's own Markdown copy row follows the menu's Rows and
    /// Columns options instead.
    pub(in crate::data_grid_panel) fn copy_cells_as_markdown(&mut self, cx: &mut Context<Self>) {
        let copied = self.copied_cells_result(cx);
        let mut buffer: Vec<u8> = Vec::new();
        let export_result = dbflux_export::export(&copied, ExportFormat::Markdown, &mut buffer);
        let row_count = Some(copied.rows.len());
        self.finish_clipboard_copy(export_result, buffer, ExportFormat::Markdown, row_count, cx);
    }

    /// The cells Copy as Markdown takes. A selection of more than one cell
    /// yields the rows and columns it covers, as Copy as CSV takes them. A
    /// single selected cell is only the cursor, so the copy takes every
    /// loaded row, in grid order with pending inserts and unsaved edits
    /// applied. Outside the table view it is the loaded result.
    fn copied_cells_result(&self, cx: &App) -> QueryResult {
        if self.view_config.mode != crate::DataViewMode::Table {
            return self.result.clone();
        }
        let Some(table_state) = self.grid_table.table_state.as_ref() else {
            return self.result.clone();
        };
        let table_state = table_state.read(cx);

        let ranges = table_state.selection().ranges();
        let several_cells =
            ranges.len() > 1 || ranges.first().is_some_and(|range| range.start != range.end);
        if several_cells && let Some(selected) = self.selection_result(cx) {
            return selected;
        }

        if !table_state.has_pending_operations() {
            return self.result.clone();
        }

        let row_count = table_state.edit_buffer().compute_visual_order().len();
        let visual_rows: Vec<usize> = (0..row_count).collect();
        QueryResult::table(
            self.result.columns.clone(),
            self.shown_row_values(&visual_rows, cx),
            None,
            self.result.execution_time,
        )
    }
}
