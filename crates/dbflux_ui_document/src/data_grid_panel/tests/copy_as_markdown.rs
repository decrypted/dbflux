//! The Markdown row of the cell menu's Copy as submenu and the
//! `ResultsCopyAsMarkdown` command both copy the selected range (or the whole
//! loaded result for one cell) as a Markdown table.

use super::*;
use crate::data_grid_panel::context_menu::tree::{MenuNode, MenuTarget};
use dbflux_components::components::data_table::{ContextMenuAction, DataTableState};

const SELECTED_TABLE: &str = "| id | name |\n| --- | --- |\n| 1 | row 1 |\n| 2 | row 2 |\n";

fn result_grid(
    cx: &mut TestAppContext,
) -> (
    gpui::Entity<DataGridPanel>,
    gpui::Entity<DataTableState>,
    &mut VisualTestContext,
) {
    init_test_runtime(cx);

    let app_state = isolated_test_app_state(cx);
    let (_host, panel, window) = host_result_grid(cx, app_state);
    let table_state = window.update(|_, cx| {
        panel
            .read(cx)
            .grid_table
            .table_state
            .clone()
            .expect("the result grid builds its table")
    });

    (panel, table_state, window)
}

fn select_two_rows(window: &mut VisualTestContext, table_state: &gpui::Entity<DataTableState>) {
    window.update(|_, cx| {
        table_state.update(cx, |state, cx| {
            state.select_cell(CellCoord::new(0, 0), cx);
            state.extend_selection(CellCoord::new(1, 1), cx);
        });
    });
}

fn clipboard_text(window: &mut VisualTestContext) -> String {
    window.update(|_, cx| {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default()
    })
}

fn open_cell_menu_tree(
    panel: &gpui::Entity<DataGridPanel>,
    window: &mut VisualTestContext,
) -> Vec<MenuNode> {
    window.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.open_context_menu_at_selection(window, cx);
            let menu = panel.context_menu.as_ref().expect("the cell menu opens");
            panel.context_menu_tree(menu, cx)
        })
    })
}

/// The cell menu has one Markdown row, in the Copy as submenu that follows
/// Copy.
#[gpui::test]
fn the_cell_menu_lists_copy_as_markdown_under_copy_as(cx: &mut TestAppContext) {
    let (panel, table_state, window) = result_grid(cx);
    select_two_rows(window, &table_state);

    let tree = open_cell_menu_tree(&panel, window);

    let selectable: Vec<&MenuNode> = tree.iter().filter(|node| node.is_selectable()).collect();
    assert!(matches!(selectable.first(), Some(MenuNode::Entry(entry)) if &*entry.id == "copy"));
    let Some(MenuNode::Submenu(copy_as)) = selectable.get(1) else {
        panic!("Copy as follows Copy");
    };
    assert_eq!(copy_as.id, "copy-as");

    let markdown_rows: Vec<_> = copy_as
        .children
        .iter()
        .filter_map(|node| match node {
            MenuNode::Entry(entry)
                if entry.target == MenuTarget::Action(ContextMenuAction::CopyAsMarkdown) =>
            {
                Some(entry)
            }
            _ => None,
        })
        .collect();
    assert_eq!(markdown_rows.len(), 1, "one Markdown row");
    assert_eq!(markdown_rows[0].id.to_string(), "copy-as-markdown");
    assert_eq!(
        markdown_rows[0].label.to_string(),
        dbflux_i18n::t!("document.data.context_menu.copy_as.markdown")
    );
    assert!(
        !tree.iter().any(|node| matches!(
            node,
            MenuNode::Entry(entry)
                if entry.target == MenuTarget::Action(ContextMenuAction::CopyAsMarkdown)
        )),
        "no second Markdown row at the top level"
    );
}

#[gpui::test]
fn activating_the_menu_row_copies_the_selected_range_as_markdown(cx: &mut TestAppContext) {
    let (panel, table_state, window) = result_grid(cx);
    select_two_rows(window, &table_state);
    open_cell_menu_tree(&panel, window);

    window.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.handle_context_menu_action(ContextMenuAction::CopyAsMarkdown, window, cx);
        });
    });

    assert_eq!(clipboard_text(window), SELECTED_TABLE);
    assert!(window.update(|_, cx| panel.read(cx).context_menu.is_none()));
}

#[gpui::test]
fn the_command_copies_the_selected_range_as_markdown(cx: &mut TestAppContext) {
    let (panel, table_state, window) = result_grid(cx);
    select_two_rows(window, &table_state);

    let handled = window.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.dispatch_command(Command::ResultsCopyAsMarkdown, window, cx)
        })
    });

    assert!(handled);
    assert_eq!(clipboard_text(window), SELECTED_TABLE);
}

#[gpui::test]
fn the_command_copies_the_whole_result_for_a_single_cell(cx: &mut TestAppContext) {
    let (panel, table_state, window) = result_grid(cx);
    window.update(|_, cx| {
        table_state.update(cx, |state, cx| state.select_cell(CellCoord::new(1, 1), cx));
    });

    window.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.dispatch_command(Command::ResultsCopyAsMarkdown, window, cx)
        })
    });

    assert_eq!(
        clipboard_text(window),
        "| id | name |\n| --- | --- |\n| 1 | row 1 |\n| 2 | row 2 |\n| 3 | row 3 |\n"
    );
}

fn right_click_cell(
    window: &mut VisualTestContext,
    table_state: &gpui::Entity<DataTableState>,
    coord: CellCoord,
) {
    window.update(|window, cx| {
        table_state.update(cx, |state, cx| {
            state.request_cell_context_menu(
                coord,
                gpui::point(gpui::px(0.0), gpui::px(0.0)),
                window,
                cx,
            );
        });
    });
    window.run_until_parked();
}

fn selection_corners(
    window: &mut VisualTestContext,
    table_state: &gpui::Entity<DataTableState>,
) -> (Option<CellCoord>, Option<CellCoord>) {
    window.update(|_, cx| {
        let selection = table_state.read(cx).selection();
        (selection.anchor, selection.active)
    })
}

#[gpui::test]
fn right_clicking_inside_the_selection_keeps_it_and_copies_the_range(cx: &mut TestAppContext) {
    let (panel, table_state, window) = result_grid(cx);
    select_two_rows(window, &table_state);

    right_click_cell(window, &table_state, CellCoord::new(1, 0));

    assert_eq!(
        selection_corners(window, &table_state),
        (Some(CellCoord::new(0, 0)), Some(CellCoord::new(1, 1)))
    );
    assert!(window.update(|_, cx| panel.read(cx).context_menu.is_some()));

    window.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.handle_context_menu_action(ContextMenuAction::CopyAsMarkdown, window, cx);
        });
    });
    assert_eq!(clipboard_text(window), SELECTED_TABLE);
}

#[gpui::test]
fn right_clicking_outside_the_selection_selects_the_clicked_cell(cx: &mut TestAppContext) {
    let (panel, table_state, window) = result_grid(cx);
    select_two_rows(window, &table_state);

    right_click_cell(window, &table_state, CellCoord::new(2, 1));

    assert_eq!(
        selection_corners(window, &table_state),
        (Some(CellCoord::new(2, 1)), Some(CellCoord::new(2, 1)))
    );
    assert!(window.update(|_, cx| panel.read(cx).context_menu.is_some()));
}

/// A pointer click on a menu row reaches the panel. The row's handler runs
/// while the window is being updated, so the panel must take that window
/// from the handler instead of looking its window up again.
#[gpui::test]
fn clicking_the_copy_row_copies_the_range_and_closes_the_menu(cx: &mut TestAppContext) {
    let (panel, table_state, window) = result_grid(cx);
    select_two_rows(window, &table_state);
    right_click_cell(window, &table_state, CellCoord::new(1, 0));

    let copy_row = window
        .debug_bounds("context-menu-row-copy")
        .expect("the menu draws its Copy row");
    window.simulate_click(copy_row.center(), gpui::Modifiers::default());
    window.run_until_parked();

    assert_eq!(
        clipboard_text(window),
        "1\trow 1\n2\trow 2",
        "the click runs the Copy row"
    );
    assert!(
        window.update(|_, cx| panel.read(cx).context_menu.is_none()),
        "the click closes the menu"
    );
}
