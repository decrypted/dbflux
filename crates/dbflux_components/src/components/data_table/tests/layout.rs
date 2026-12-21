use gpui::{Modifiers, MouseButton, TestAppContext, point, px};

use super::super::model::CellValue;
use super::super::selection::CellCoord;
use super::super::{DataTableState, ModelSwap};
use super::{model, render_table};

fn names_model(rows: usize) -> std::sync::Arc<super::super::model::TableModel> {
    model(&["id", "name", "email", "created_at"], rows, |row, col| {
        CellValue::text(&format!("r{row}c{col}"))
    })
}

/// Left edges of the drawn headers, by model column; `None` for a header
/// that is not drawn.
fn header_lefts(
    visual: &mut gpui::VisualTestContext,
    col_count: usize,
) -> Vec<Option<gpui::Pixels>> {
    (0..col_count)
        .map(|col| {
            visual
                .debug_bounds(Box::leak(format!("header-col-{col}").into_boxed_str()))
                .map(|bounds| bounds.origin.x)
        })
        .collect()
}

/// A hidden column draws no header, a moved one draws where it was moved,
/// and the arrow keys walk the columns in that screen order.
#[gpui::test]
fn hidden_and_moved_columns_follow_the_screen_order(cx: &mut TestAppContext) {
    let (state, visual) = render_table(cx, names_model(3));

    visual.update(|_, cx| {
        state.update(cx, |state, cx| {
            assert!(state.hide_column(1, cx));
            assert!(state.move_column(3, 0, cx));
        });
    });
    visual.run_until_parked();

    let lefts = header_lefts(visual, 4);
    assert_eq!(lefts[1], None, "the hidden `name` draws no header");
    let (id, email, created) = (
        lefts[0].expect("id"),
        lefts[2].expect("email"),
        lefts[3].expect("created_at"),
    );
    assert!(
        created < id && id < email,
        "screen order created_at, id, email"
    );

    let walk = visual.update(|_, cx| {
        state.update(cx, |state, cx| {
            state.select_cell(CellCoord::new(0, 3), cx);
            let mut cols = vec![3];
            for _ in 0..3 {
                state.move_active(super::super::Direction::Right, false, cx);
                cols.push(state.selection().active.map_or(usize::MAX, |cell| cell.col));
            }
            cols
        })
    });
    assert_eq!(
        walk,
        [3, 0, 2, 2],
        "Right walks created_at, id, email and stops"
    );
}

/// Drags the header of model column `from` onto the header of `to`.
fn drag_header(visual: &mut gpui::VisualTestContext, from: usize, to: usize) {
    let source = visual
        .debug_bounds(Box::leak(format!("header-col-{from}").into_boxed_str()))
        .expect("the dragged header is drawn");
    let target = visual
        .debug_bounds(Box::leak(format!("header-col-{to}").into_boxed_str()))
        .expect("the target header is drawn");
    let start = gpui::point(source.origin.x + gpui::px(10.0), source.center().y);
    let end = gpui::point(target.origin.x + gpui::px(10.0), target.center().y);

    visual.simulate_event(gpui::MouseDownEvent {
        position: start,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    for step in 1..=4 {
        let x = start.x + (end.x - start.x) * (step as f32 / 4.0);
        visual.simulate_event(gpui::MouseMoveEvent {
            position: gpui::point(x, start.y),
            modifiers: Modifiers::default(),
            pressed_button: Some(MouseButton::Left),
        });
    }
    visual.simulate_event(gpui::MouseUpEvent {
        position: end,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 1,
    });
    visual.run_until_parked();
}

/// Dragging a header onto another moves its column into that place, in a
/// table whose host lets columns be reordered.
#[gpui::test]
fn dragging_a_header_onto_another_moves_the_column(cx: &mut TestAppContext) {
    let (state, visual) = render_table(cx, names_model(3));
    visual.update(|_, cx| state.update(cx, |state, _| state.set_columns_reorderable(true)));
    visual.run_until_parked();

    drag_header(visual, 2, 0);

    let order = visual.update(|_, cx| state.read(cx).visible_columns().to_vec());
    assert_eq!(order, [2, 0, 1, 3], "`email` takes the place of `id`");
}

/// Reordering is opt-in: in a table whose host did not ask for it (the CSV
/// editor, where a rename or a save reads the file's own column order) a
/// header drag leaves the columns where they are.
#[gpui::test]
fn a_header_drag_moves_nothing_unless_the_host_opts_in(cx: &mut TestAppContext) {
    let (state, visual) = render_table(cx, names_model(3));
    assert!(visual.update(|_, cx| !state.read(cx).columns_reorderable()));

    drag_header(visual, 2, 0);

    let order = visual.update(|_, cx| state.read(cx).visible_columns().to_vec());
    assert_eq!(order, [0, 1, 2, 3], "the model order stays");
    assert!(visual.update(|_, cx| state.read(cx).column_layout().is_identity()));
}

/// Copy reads the selection in screen order without the hidden column,
/// and a reload of the same columns keeps the layout.
#[gpui::test]
fn copy_follows_the_screen_and_a_reload_keeps_the_layout(cx: &mut TestAppContext) {
    let (state, visual) = render_table(cx, names_model(2));

    let copied = visual.update(|_, cx| {
        state.update(cx, |state, cx| {
            state.hide_column(1, cx);
            state.move_column(3, 0, cx);
            state.select_all(cx);
            state.copy_selection()
        })
    });
    assert_eq!(
        copied.as_deref(),
        Some("r0c3\tr0c0\tr0c2\nr1c3\tr1c0\tr1c2"),
        "columns as shown: created_at, id, email"
    );

    // The same columns, reordered in the model, come back with the layout.
    let reloaded = model(&["created_at", "email", "name", "id"], 1, |_, col| {
        CellValue::int(col as i64)
    });
    let shown = visual.update(|_, cx| {
        state.update(cx, |state: &mut DataTableState, cx| {
            state.set_model(reloaded, ModelSwap::KeepCursor, cx);
            state.visible_columns().to_vec()
        })
    });
    assert_eq!(
        shown,
        [0, 3, 1],
        "created_at, id, email; `name` stays hidden"
    );
}

/// Only the columns in view are built, and the range that picks them counts
/// places on screen: with a hidden and a moved column the ones drawn are the
/// ones the user scrolled to, at the place their widths put them.
#[gpui::test]
fn scrolled_columns_are_picked_by_their_place_on_screen(cx: &mut TestAppContext) {
    let names: Vec<String> = (0..30).map(|col| format!("c{col}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let (state, visual) = render_table(
        cx,
        model(&names, 2, |row, col| {
            CellValue::text(&format!("{row}-{col}"))
        }),
    );

    visual.update(|_, cx| {
        state.update(cx, |state, cx| {
            for col in 0..30 {
                state.set_column_width(col, 100.0, cx);
            }
            // On screen: c29, c0, c2, c3, ... c28.
            state.hide_column(1, cx);
            state.move_column(29, 0, cx);
        });
    });
    visual.run_until_parked();
    let first = visual
        .debug_bounds("header-col-29")
        .expect("the moved column leads");

    visual.update(|_, cx| {
        state.update(cx, |state, cx| {
            state
                .horizontal_scroll_handle()
                .set_offset(point(px(-1000.0), px(0.0)));
            state.sync_horizontal_offset(cx);
        });
    });
    visual.run_until_parked();

    assert!(
        visual.debug_bounds("header-col-29").is_none(),
        "the leading column scrolled out and is not built"
    );
    // With c1 hidden and c29 first, c10 starts 1000 px in.
    let scrolled = visual
        .debug_bounds("header-col-10")
        .expect("the column scrolled to is drawn");
    assert_eq!(scrolled.origin.x, first.origin.x);

    let range = visual.update(|_, cx| state.read(cx).visible_column_range());
    assert!(
        range.is_some_and(|range| range.contains(&10) && range.end <= 29),
        "the range stays within the 29 shown columns"
    );
}
