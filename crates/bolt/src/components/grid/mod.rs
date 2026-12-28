//! The grid's header row, row list and cell painter, over [`crate::data`].
//!
//! A row-and-cell renderer that reads only the data contract: it asks a
//! [`RowSource`] for columns, cells and row states and paints them with the
//! design system's tokens and primitives. Everything it needs beyond the
//! data — the active cell, the selection, the inline editor, the reference
//! row, the icons a nested value and a reference row draw — the host
//! supplies through [`GridHost`], and the host's answers to clicks arrive
//! as callbacks, so this module owns no interaction policy and no data
//! ownership of its own.
//!
//! The colors the rows and the header paint with are resolved once by the
//! host into a [`GridColors`], so the renderers below never demand the
//! host's theme type.
//!
//! The rendering decisions this module pins, asserted in `tests.rs`: the
//! background order per cell (group wash, dirty mark, selection, transition
//! wash, active chamfer), the color precedence between a transition and its
//! tone, italic and strike per tone and row state, the two-tone span
//! suppression (a secondary span replaces the cell's own display text), and
//! the nested braces plus the array-only chevron.

mod overflow;
mod resize;
#[cfg(test)]
mod tests;

use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::{
    AccessibleAction, AnyElement, App, ClickEvent, Div, ElementId, FontWeight, Hsla,
    InteractiveElement, IntoElement, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    ParentElement, Pixels, Role, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Window, div, px,
};
use gpui_component::Theme;

use crate::data::{
    CellAlignment, CellContent, CellTone, CellView, NestedMarker, RowSource, RowVisualState,
};
use crate::icon::IconSource;
use crate::primitives::{Chamfer, ChamferRing, Icon};
use crate::tokens::{ChromeColors, CollectionMetrics, GridMetrics, RowColors};

pub use overflow::GridOverflow;
pub use resize::{
    ColumnResize, ColumnResizeDrag, MIN_COLUMN_WIDTH, RESIZE_HANDLE_WIDTH, apply_column_resize,
    clamp_column_width, column_resize_handle, column_resize_handle_with_fit, track_column_resize,
};

/// Coordinate of one cell in the grid, as the renderer addresses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GridCellCoord {
    /// Row index in the order the grid paints.
    pub row: usize,
    /// Column index.
    pub col: usize,
}

impl GridCellCoord {
    pub fn new(row: usize, col: usize) -> Self {
        Self { row, col }
    }
}

/// The colors the grid's rows and header paint with, resolved once by the
/// host from the active theme. [`cell_paint`], [`render_rows`] and
/// [`render_header`] read these instead of the theme, so the grid's
/// signatures never demand the host's theme type.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridColors {
    /// Ordinary text.
    pub foreground: Hsla,
    /// Secondary text: a pending-delete row's cells, a header's type label.
    pub muted_foreground: Hsla,
    /// Quiet text on the surface: the missing-field tone, the row-number
    /// gutter, the header's bottom edge.
    pub input: Hsla,
    /// The nested-summary tone.
    pub info: Hsla,
    /// The palette's warning color: a transition's text, the dirty accent,
    /// the `Warning` tone.
    pub warning: Hsla,
    /// The palette's success color: the `Success` tone.
    pub success: Hsla,
    /// The palette's danger color: the `Danger` tone.
    pub danger: Hsla,
    /// The focus-ring tint: the inline editor's border.
    pub ring: Hsla,
    /// The surface the inline editor draws over.
    pub background: Hsla,
    /// The separator between header cells.
    pub border: Hsla,
    /// A data row's 1 px bottom edge.
    pub table_row_border: Hsla,
    /// The row holding the active cell.
    pub table_active: Hsla,
    /// Every second row's alternating wash.
    pub table_even: Hsla,
    /// The header strip's background.
    pub table_head: Hsla,
    /// Strong text: the active cell and the header names, as
    /// [`ChromeColors::strong`] resolves it.
    pub strong: Hsla,
    /// The accent tint: the selection and focus washes, the reference row,
    /// a grouped column's header and cells, as [`ChromeColors::tint`]
    /// resolves it.
    pub tint: Hsla,
    /// The row washes, as [`RowColors`] derives them from the theme.
    pub row_saving: Hsla,
    pub row_error: Hsla,
    pub row_insert: Hsla,
    pub row_delete: Hsla,
    /// The unsaved-edit cell wash, as [`RowColors::dirty`] derives it.
    pub cell_dirty: Hsla,
}

impl GridColors {
    /// Resolve the grid's colors from the active theme, through the same
    /// token helpers the grid drew with before they took a theme.
    pub fn of(theme: &Theme) -> Self {
        Self {
            foreground: theme.foreground,
            muted_foreground: theme.muted_foreground,
            input: theme.input,
            info: theme.info,
            warning: theme.warning,
            success: theme.success,
            danger: theme.danger,
            ring: theme.ring,
            background: theme.background,
            border: theme.border,
            table_row_border: theme.table_row_border,
            table_active: theme.table_active,
            table_even: theme.table_even,
            table_head: theme.table_head,
            strong: ChromeColors::strong(theme),
            tint: ChromeColors::tint(theme),
            row_saving: RowColors::saving(theme),
            row_error: RowColors::error(theme),
            row_insert: RowColors::insert(theme),
            row_delete: RowColors::delete(theme),
            cell_dirty: RowColors::dirty(theme),
        }
    }
}

/// The host state one row render reads: the facts the data contract does
/// not carry and the interaction the renderer must not own.
///
/// The click callbacks are `Arc` because gpui handlers are `'static`; the
/// selection test is borrowed because the renderer calls it synchronously
/// while it paints.
pub struct GridHost<'a> {
    /// Width per column index, as the host has laid the columns out.
    pub column_widths: &'a [f32],
    /// The cell the keyboard cursor sits on. It draws the active wash and
    /// ring, and its row draws the active-row background.
    pub active: Option<GridCellCoord>,
    /// The cell that hosts the inline editor.
    pub editing: Option<GridCellCoord>,
    /// Whether a cell lies inside the host's selection. The selection
    /// semantics (anchor, ranges, whole rows) stay the host's.
    pub is_selected: &'a dyn Fn(GridCellCoord) -> bool,
    /// Whether the grid pins a reference row on top: row 0 then draws as the
    /// reference and the rest are numbered from 1.
    pub reference_row: bool,
    /// A cell was left-clicked. The event carries the click count, so the
    /// host distinguishes a double-click (step into the editor) from a
    /// single one (move the selection).
    pub on_cell_click: Arc<dyn Fn(GridCellCoord, &ClickEvent, &mut Window, &mut App)>,
    /// A cell was right-clicked; the host opens its context menu.
    pub on_cell_context: Arc<dyn Fn(GridCellCoord, &MouseDownEvent, &mut Window, &mut App)>,
    /// Icon drawn before a nested-value summary (the braces marker).
    pub braces_icon: IconSource,
    /// Icon drawn after an array summary, marking the step-in affordance.
    pub chevron_icon: IconSource,
    /// Icon drawn in the gutter of the reference row.
    pub reference_icon: IconSource,
    /// The source columns the rows draw, in the order they draw them, for a
    /// host that hides or reorders columns. `None` draws every column in the
    /// source's order. Cell coordinates and widths stay source column
    /// indices either way.
    pub columns: Option<&'a [usize]>,
    /// The leading drawn columns the host keeps at the grid's left edge, and
    /// the strip it holds them in. `None` scrolls every column.
    pub pinned: Option<GridPinned<'a>>,
    /// A left press on a cell, before the release that completes a click,
    /// so the host can start a drag selection on it.
    pub on_cell_press: Option<GridCellMouseDown>,
    /// The pointer moved over a cell with the left button held.
    pub on_cell_drag: Option<GridCellMouseMove>,
    /// A click with another button than the primary one (the middle one)
    /// on a cell.
    pub on_cell_aux_click: Option<GridCellClick>,
    /// A left press on a row's number, or its accessible click (with no
    /// modifiers). With it set the gutter cell is a button named by the
    /// row's number.
    pub on_row_press: Option<GridRowPress>,
    /// The columns to build cells for, as places in the drawing order of
    /// [`Self::columns`]; `None` builds every drawn column. The columns
    /// before the range are covered by one spacer of their width, so a wide
    /// result builds only the cells the viewport can show. The pinned columns
    /// are drawn whether the range holds them or not.
    pub visible_columns: Option<Range<usize>>,
}

/// A cell callback taking the press that reached it.
pub type GridCellMouseDown = Arc<dyn Fn(GridCellCoord, &MouseDownEvent, &mut Window, &mut App)>;

/// A cell callback taking the pointer move that reached it.
pub type GridCellMouseMove = Arc<dyn Fn(GridCellCoord, &MouseMoveEvent, &mut Window, &mut App)>;

/// A cell callback taking the click that reached it.
pub type GridCellClick = Arc<dyn Fn(GridCellCoord, &ClickEvent, &mut Window, &mut App)>;

/// Pinned leading columns, as [`GridHost::pinned`] describes them.
pub struct GridPinned<'a> {
    /// How many of the drawn columns are pinned.
    pub count: usize,
    /// Their total width, which a spacer keeps free in the scrolling part
    /// so the other cells stay where they are.
    pub width: f32,
    /// Builds the strip drawn over the row's left edge: it takes the row's
    /// fill (`None` for a plain row), the gutter cell and the pinned cells.
    pub strip: &'a dyn Fn(Option<Hsla>, AnyElement, Vec<AnyElement>) -> AnyElement,
}

/// A row-number callback taking the row and the modifiers held.
pub type GridRowPress = Arc<dyn Fn(usize, Modifiers, &mut Window, &mut App)>;

/// The paint decisions one cell derives from the [`CellView`] contract plus
/// the host state that is not data (the active cell, the row's pending
/// delete). Split from the element builder so every branch the painter takes
/// is assertable without pixels.
#[derive(Clone)]
pub struct CellPaint {
    /// The color of the cell's leading text.
    pub text_color: Hsla,
    pub italic: bool,
    pub line_through: bool,
    /// The relational dirty mark: a dirty background and a 2px warning
    /// accent. A document grid stages its edits as transitions instead.
    pub dirty_mark: bool,
    /// The document transition: a warning wash and a chamfer, whatever the
    /// tone says.
    pub transition: bool,
    /// The group wash of a grouped document column.
    pub group_wash: bool,
}

/// Derive one cell's paint decisions from its view, its column's group
/// membership, its row's pending-delete state and whether it is active.
pub fn cell_paint(
    view: &CellView,
    group_child: bool,
    row_pending_delete: bool,
    is_active: bool,
    colors: &GridColors,
    null_color: Hsla,
) -> CellPaint {
    let transition = matches!(view.content, CellContent::Transition { .. });
    let text_color = if transition {
        // The transition takes the color precedence over the tone.
        colors.warning
    } else if row_pending_delete && !matches!(view.tone, CellTone::Missing | CellTone::Nested) {
        colors.muted_foreground
    } else {
        match view.tone {
            CellTone::Missing => colors.input,
            CellTone::Nested => colors.info,
            CellTone::PendingDelete | CellTone::Muted => colors.muted_foreground,
            CellTone::Null => null_color,
            CellTone::Success => colors.success,
            CellTone::Warning => colors.warning,
            CellTone::Danger => colors.danger,
            CellTone::Expression => colors.tint,
            CellTone::Normal | CellTone::PendingInsert | CellTone::Error => {
                if is_active {
                    colors.strong
                } else {
                    colors.foreground
                }
            }
        }
    };

    CellPaint {
        text_color,
        italic: matches!(
            view.tone,
            CellTone::Null | CellTone::Muted | CellTone::Missing
        ),
        line_through: row_pending_delete,
        // The mark follows the edit-state fact, not the tone: a staged null
        // draws the null styling and the mark at once, which a single tone
        // cannot express.
        dirty_mark: !transition && view.dirty,
        transition,
        group_wash: group_child,
    }
}

/// Renders the visible rows for a `uniform_list`.
///
/// `editor` is the inline editor element the host composed for its editing
/// cell (a dropdown when the cell enumerates values, a text input
/// otherwise), or nothing when the cell cannot open an editor yet. It is
/// consumed by the one visible cell that is editing; an editing cell with
/// no editor paints as a plain cell, as before.
#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::too_many_lines,
    reason = "legacy; split into helpers before extending"
)]
pub fn render_rows(
    visible_range: Range<usize>,
    source: &dyn RowSource,
    host: &GridHost<'_>,
    editor: Option<AnyElement>,
    total_width: f32,
    font_size: Pixels,
    row_height: Pixels,
    nested_icon: Pixels,
    null_color: Hsla,
    colors: &GridColors,
) -> Vec<AnyElement> {
    let mut editor = editor;

    let screen_columns: Vec<usize> = match host.columns {
        Some(columns) => columns.to_vec(),
        None => (0..source.column_count()).collect(),
    };
    let pinned_count = host.pinned.as_ref().map_or(0, |pinned| pinned.count);
    let (pinned_columns, scrolled_columns) =
        screen_columns.split_at(pinned_count.min(screen_columns.len()));
    let in_view = host
        .visible_columns
        .clone()
        .map_or(0..scrolled_columns.len(), |range| {
            let place = |place: usize| {
                place
                    .saturating_sub(pinned_columns.len())
                    .min(scrolled_columns.len())
            };
            place(range.start)..place(range.end)
        });
    let leading_width: f32 = scrolled_columns
        .iter()
        .take(in_view.start)
        .map(|&col_ix| column_width_or(host.column_widths, col_ix))
        .sum();
    // The pinned columns are drawn however far the others scrolled.
    let mut drawn = pinned_columns.to_vec();
    drawn.extend_from_slice(scrolled_columns.get(in_view).unwrap_or_default());
    let drawn_columns = drawn_columns(source, &drawn);

    visible_range
        .map(|visual_ix| {
            let row_state = source.row_state(visual_ix);

            // Row background based on state
            // - Dirty: cell-level only (no row bg)
            // - Saving: warning background
            // - Error: danger background
            // - PendingInsert: green-ish to indicate new row
            // - PendingDelete: red-ish with visual indication of deletion
            let row_bg = match row_state {
                RowVisualState::Dirty => None, // Cell-level only — see dirty cell highlight below
                RowVisualState::Saving => Some(colors.row_saving),
                RowVisualState::Error => Some(colors.row_error),
                RowVisualState::Clean => None,
                RowVisualState::PendingInsert => Some(colors.row_insert),
                RowVisualState::PendingDelete => Some(colors.row_delete),
            };

            let is_pending_delete = row_state == RowVisualState::PendingDelete;
            let is_active_row = host.active.is_some_and(|active| active.row == visual_ix);
            let tint = colors.tint;
            let cell_wash = tint.opacity(GridMetrics::CELL_SELECTED_ALPHA);
            let is_reference_row = host.reference_row && visual_ix == 0;
            // Under a reference row the others are numbered from 1, so the
            // number reads as their rank.
            let row_number = if host.reference_row {
                visual_ix
            } else {
                visual_ix + 1
            };

            let cells: Vec<AnyElement> = drawn_columns
                .iter()
                .map(|&(col_ix, group_child)| {
                    let view = source.cell(visual_ix, col_ix).unwrap_or_else(|| {
                        CellView::new(
                            SharedString::default(),
                            CellTone::Normal,
                            CellAlignment::Left,
                        )
                    });
                    let width = column_width_or(host.column_widths, col_ix);
                    let coord = GridCellCoord::new(visual_ix, col_ix);
                    let is_selected = (host.is_selected)(coord);
                    let is_active = host.active == Some(coord);
                    let is_editing = host.editing == Some(coord);

                    if is_editing && let Some(editor_element) = editor.take() {
                        return div()
                            .id(("cell", visual_ix * 10000 + col_ix))
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .h_full()
                            .w(px(width))
                            .overflow_hidden()
                            .border_1()
                            .border_color(colors.ring)
                            .bg(colors.background)
                            .child(editor_element)
                            .into_any_element();
                    }

                    let paint = cell_paint(
                        &view,
                        group_child,
                        is_pending_delete,
                        is_active,
                        colors,
                        null_color,
                    );

                    // The text the cell leads with: the contract's plain text,
                    // or the transition composed for drawing.
                    let content_text: SharedString = match &view.content {
                        CellContent::Plain(text) => text.clone(),
                        CellContent::Transition { from, to } => {
                            format!("{from} \u{2192} {to}").into()
                        }
                    };
                    let secondary = view.secondary.clone();
                    let has_secondary = secondary.is_some();

                    div()
                        .id(("cell", visual_ix * 10000 + col_ix))
                        .relative()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .h_full()
                        .w(px(width))
                        .px(GridMetrics::CELL_PADDING_X)
                        .overflow_hidden()
                        .cursor_pointer()
                        // Highlight individual dirty cells (like DBeaver).
                        // Uses RowColors::dirty for the background and the
                        // theme warning for the 2px left accent stroke.
                        .when(paint.group_wash, |d| {
                            d.bg(tint.opacity(CollectionMetrics::GROUP_CHILD_CELL_ALPHA))
                        })
                        .when(paint.dirty_mark, |d| {
                            d.bg(colors.cell_dirty)
                                .border_l_2()
                                .border_color(colors.warning)
                        })
                        .when(is_selected || is_active, |d| d.bg(cell_wash))
                        .when(paint.transition, |d| {
                            d.bg(colors.warning.opacity(CollectionMetrics::EDITED_CELL_ALPHA))
                                .child(
                                    Chamfer::new(Pixels::ZERO)
                                        .ring(ChamferRing::focus(colors.warning)),
                                )
                        })
                        // Focused cell: 1.5 px tint ring inside the cell. No
                        // cut: cells hold data.
                        .when(is_active, |d| {
                            d.child(Chamfer::new(Pixels::ZERO).ring(ChamferRing::focus(tint)))
                        })
                        .when(paint.italic, |d| d.italic())
                        .when(paint.line_through, |d| d.line_through())
                        .map(|d| with_cell_callbacks(d, coord, host))
                        .on_click({
                            let on_cell_click = Arc::clone(&host.on_cell_click);
                            move |event: &ClickEvent, window, cx| {
                                on_cell_click(coord, event, window, cx)
                            }
                        })
                        .on_mouse_down(gpui::MouseButton::Right, {
                            let on_cell_context = Arc::clone(&host.on_cell_context);
                            move |event: &MouseDownEvent, window, cx| {
                                on_cell_context(coord, event, window, cx)
                            }
                        })
                        .when_some(view.nested, |d, _| {
                            d.gap(GridMetrics::HEADER_GAP).child(
                                div()
                                    .debug_selector(|| "table-cell-braces".to_string())
                                    .child(
                                        Icon::new(host.braces_icon.clone())
                                            .size(nested_icon)
                                            .color(paint.text_color),
                                    ),
                            )
                        })
                        // A resolved foreign key draws its label in the
                        // cell's text color with the raw id muted after it;
                        // the pair replaces the cell's own display text.
                        .when_some(secondary, |d, span| {
                            d.child(
                                div()
                                    .debug_selector(|| "table-cell-label".to_string())
                                    .min_w_0()
                                    .truncate()
                                    .text_size(font_size)
                                    .text_color(paint.text_color)
                                    .child(content_text.clone()),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "table-cell-secondary".to_string())
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(font_size)
                                    .text_color(match span.tone {
                                        CellTone::Missing => colors.input,
                                        CellTone::Nested => colors.info,
                                        CellTone::PendingDelete | CellTone::Muted => {
                                            colors.muted_foreground
                                        }
                                        CellTone::Null => null_color,
                                        CellTone::Success => colors.success,
                                        CellTone::Warning => colors.warning,
                                        CellTone::Danger => colors.danger,
                                        CellTone::Expression => colors.tint,
                                        CellTone::Normal
                                        | CellTone::PendingInsert
                                        | CellTone::Error => colors.foreground,
                                    })
                                    .child(span.text.to_string()),
                            )
                        })
                        .when(!has_secondary, |d| {
                            d.child(
                                div()
                                    .debug_selector(|| "table-cell-text".to_string())
                                    .min_w_0()
                                    .truncate()
                                    .text_size(font_size)
                                    .text_color(paint.text_color)
                                    .child(content_text),
                            )
                        })
                        .when(view.nested == Some(NestedMarker { is_array: true }), |d| {
                            d.child(
                                div()
                                    .debug_selector(|| "table-cell-chevron".to_string())
                                    .child(
                                        Icon::new(host.chevron_icon.clone())
                                            .size(nested_icon)
                                            .color(paint.text_color),
                                    ),
                            )
                        })
                        .into_any_element()
                })
                .collect();

            // Row state background (dirty=yellow, error=red); otherwise the
            // reference row, the row holding the focused cell and every
            // second clean row take their washes. A pinned strip repeats the
            // fill over its own base.
            let row_fill = row_bg.or(if is_reference_row {
                Some(tint.opacity(GridMetrics::REFERENCE_ROW_ALPHA))
            } else if is_active_row {
                Some(colors.table_active)
            } else if visual_ix % 2 == 1 {
                Some(colors.table_even)
            } else {
                None
            });

            let gutter = div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_end()
                .w(GridMetrics::ROW_NUMBER_WIDTH)
                .h_full()
                .pr(GridMetrics::CELL_PADDING_X)
                .text_size(font_size)
                .text_color(if is_active_row || is_reference_row {
                    tint
                } else {
                    colors.input
                })
                .map(|gutter| {
                    if is_reference_row {
                        gutter.child(
                            Icon::new(host.reference_icon.clone())
                                .size(nested_icon)
                                .color(tint),
                        )
                    } else {
                        gutter.child(row_number.to_string())
                    }
                });
            let gutter = row_number_cell(gutter, visual_ix, row_number, host);

            let row = div()
                .id(("row", visual_ix))
                .relative()
                .flex()
                .flex_shrink_0()
                .w(px(total_width))
                .h(row_height)
                .overflow_hidden()
                .border_b_1()
                .border_color(colors.table_row_border)
                .when_some(row_fill, |d, fill| d.bg(fill))
                .when(row_bg.is_none() && is_reference_row, |d| {
                    d.border_color(tint.opacity(GridMetrics::REFERENCE_ROW_BORDER_ALPHA))
                });

            place_cells(
                row,
                gutter,
                cells,
                leading_width,
                row_fill,
                host.pinned.as_ref(),
            )
        })
        .collect()
}

/// The source columns the rows draw, in drawing order, each with its group
/// flag. Built once per render and only for the drawn columns: a flattened
/// collection can hide hundreds of them, and a flag kept apart from its
/// column index could be read by the wrong one.
fn drawn_columns(source: &dyn RowSource, columns: &[usize]) -> Vec<(usize, bool)> {
    columns
        .iter()
        .map(|&col_ix| {
            let group_child = source
                .column(col_ix)
                .is_some_and(|column| column.group_child);
            (col_ix, group_child)
        })
        .collect()
}

/// A drag only counts with the left button held: a move after the release
/// must not extend the selection.
fn with_cell_callbacks(
    cell: Stateful<Div>,
    coord: GridCellCoord,
    host: &GridHost<'_>,
) -> Stateful<Div> {
    cell.when_some(host.on_cell_press.clone(), |d, on_press| {
        d.on_mouse_down(MouseButton::Left, move |event, window, cx| {
            on_press(coord, event, window, cx)
        })
    })
    .when_some(host.on_cell_aux_click.clone(), |d, on_aux| {
        d.on_aux_click(move |event: &ClickEvent, window, cx| on_aux(coord, event, window, cx))
    })
    .when_some(host.on_cell_drag.clone(), |d, on_drag| {
        d.on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
            if event.pressed_button == Some(MouseButton::Left) {
                on_drag(coord, event, window, cx)
            }
        })
    })
}

/// With [`GridHost::on_row_press`] set the row number is a button. The row
/// is selected on press, before the release a click needs, so a drag can
/// start from it.
fn row_number_cell(
    gutter: Div,
    visual_ix: usize,
    row_number: usize,
    host: &GridHost<'_>,
) -> AnyElement {
    let Some(on_press) = host.on_row_press.clone() else {
        return gutter.into_any_element();
    };
    let on_accessible_press = Arc::clone(&on_press);
    gutter
        .id(("row-number", visual_ix))
        .role(Role::Button)
        .aria_label(SharedString::from(row_number.to_string()))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            on_press(visual_ix, event.modifiers, window, cx)
        })
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            on_accessible_press(visual_ix, Modifiers::default(), window, cx)
        })
        .into_any_element()
}

/// With pinned columns the gutter and the pinned cells move into the host's
/// strip, and a spacer of the same width keeps the scrolling cells where they
/// were. `leading_width` stands in for the scrolling columns left of the
/// first one built.
fn place_cells(
    row: Stateful<Div>,
    gutter: AnyElement,
    mut cells: Vec<AnyElement>,
    leading_width: f32,
    row_fill: Option<Hsla>,
    pinned: Option<&GridPinned<'_>>,
) -> AnyElement {
    let Some(pinned) = pinned.filter(|pinned| pinned.count > 0) else {
        return row
            .child(gutter)
            .when(leading_width > 0.0, |row| {
                row.child(div().flex_shrink_0().w(px(leading_width)))
            })
            .children(cells)
            .into_any_element();
    };

    let scrolled = cells.split_off(pinned.count.min(cells.len()));
    row.child(
        div()
            .flex_shrink_0()
            .w(GridMetrics::ROW_NUMBER_WIDTH + px(pinned.width + leading_width)),
    )
    .children(scrolled)
    .child((pinned.strip)(row_fill, gutter, cells))
    .into_any_element()
}

/// The width column `col_ix` draws at: the host's laid-out width, or the
/// grid's default for a column the host has not sized.
fn column_width_or(column_widths: &[f32], col_ix: usize) -> f32 {
    column_widths
        .get(col_ix)
        .copied()
        .unwrap_or(f32::from(GridMetrics::DEFAULT_COLUMN_WIDTH))
}

/// One column's header cell as the header paints it, derived from the
/// column descriptor. Split from the element builder so the facts the
/// header paints are assertable without pixels, as [`CellPaint`] is for a
/// data cell.
#[derive(Clone, Debug, PartialEq)]
pub struct HeaderCell {
    /// The cell's element id: the caller's base name plus the column index,
    /// so the host's interactions and its UI automation can target cells by
    /// name.
    pub id: ElementId,
    /// The column's display name.
    pub name: SharedString,
    /// The engine-side type label, empty when the column has none.
    pub type_name: SharedString,
    /// The width the cell draws at: the host's laid-out width, or the
    /// grid's default, exactly as the rows draw the column.
    pub width: f32,
    /// Whether the column is a child of an expanded object group; its
    /// header cell draws the group wash.
    pub group_child: bool,
}

/// Derive the header's cells from the columns `source` answers with.
pub fn header_cells(
    id_base: impl Into<SharedString>,
    source: &dyn RowSource,
    column_widths: &[f32],
) -> Vec<HeaderCell> {
    let id_base = id_base.into();

    (0..source.column_count())
        .filter_map(|col_ix| {
            let column = source.column(col_ix)?;
            Some(HeaderCell {
                id: ElementId::named_usize(id_base.clone(), col_ix),
                name: column.name,
                type_name: column.type_name,
                width: column_width_or(column_widths, col_ix),
                group_child: column.group_child,
            })
        })
        .collect()
}

/// The accessible name of a header cell: the column name, then its type
/// label after a comma when the column has one (`"status, text"`), the two
/// texts the cell draws.
pub(crate) fn header_cell_name(name: &str, type_name: &str) -> SharedString {
    if type_name.is_empty() {
        SharedString::from(name.to_string())
    } else {
        SharedString::from(format!("{name}, {type_name}"))
    }
}

/// The column resize handles [`render_header`] lays on its cells: the drag
/// the handles start and the color a handle takes on hover.
pub struct HeaderResize<'a> {
    pub drag: &'a ColumnResizeDrag,
    pub hover: Hsla,
}

/// Renders the header row the host puts above the rows [`render_rows`]
/// draws: one cell per column of `source`, drawn after the data table's
/// own header — the strip background and 1 px bottom edge, the row-number
/// gutter the rows align with, and per cell the semibold name in the
/// strong color beside a muted type label, with the group wash on a
/// grouped column's cell. Each cell is a column-header node under its id,
/// named by its column name and type label, so automation and assistive
/// technology read the columns.
///
/// The header is static: the host owns sorting and menus. With `resize`
/// set, each cell also carries a [`column_resize_handle`] on its trailing
/// edge; the host keeps [`track_column_resize`] on its grid root and stores
/// the widths. It names the cells through `id_base` and applies the grid font family by
/// wrapping the returned element (`.font_family(fonts::grid_family(cx))`),
/// the same way it covers the rows. `header_height` is the scaled header
/// height, which the host derives from [`GridMetrics::HEADER_HEIGHT`] (see
/// `fonts::grid_header_height`).
#[allow(clippy::too_many_arguments)]
pub fn render_header(
    id_base: impl Into<SharedString>,
    source: &dyn RowSource,
    column_widths: &[f32],
    header_height: Pixels,
    total_width: f32,
    font_size: Pixels,
    type_font_size: Pixels,
    colors: &GridColors,
    resize: Option<HeaderResize<'_>>,
) -> AnyElement {
    let header_cells: Vec<AnyElement> = header_cells(id_base, source, column_widths)
        .into_iter()
        .enumerate()
        .map(|(ix, cell)| {
            let name = header_cell_name(&cell.name, &cell.type_name);
            let handle = resize
                .as_ref()
                .map(|resize| column_resize_handle(ix, cell.width, resize.drag, resize.hover));

            div()
                .debug_selector(crate::selector::id_selector(&cell.id))
                .id(cell.id)
                .relative()
                .role(Role::ColumnHeader)
                .aria_label(name)
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(GridMetrics::HEADER_GAP)
                .h_full()
                .w(px(cell.width))
                .px(GridMetrics::CELL_PADDING_X)
                .overflow_hidden()
                .border_r_1()
                .border_color(colors.border)
                .when(cell.group_child, |cell| {
                    cell.bg(colors
                        .tint
                        .opacity(CollectionMetrics::GROUP_CHILD_HEADER_ALPHA))
                })
                // Column name — primary affordance, never shrinks, as the
                // data table draws it.
                .child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_size(font_size)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.strong)
                        .child(cell.name),
                )
                // Type label — muted metadata. Shrinks and truncates first
                // when the cell runs out of horizontal space.
                .when_some(
                    (!cell.type_name.is_empty()).then_some(cell.type_name),
                    |cell, label| {
                        cell.child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(type_font_size)
                                .text_color(colors.muted_foreground)
                                .child(label),
                        )
                    },
                )
                .children(handle)
                .into_any_element()
        })
        .collect();

    div()
        .flex_shrink_0()
        .h(header_height)
        .overflow_hidden()
        .bg(colors.table_head)
        .border_b_1()
        .border_color(colors.input)
        .child(
            div()
                .flex()
                .h_full()
                .min_w(px(total_width))
                .child(div().flex_shrink_0().w(GridMetrics::ROW_NUMBER_WIDTH))
                .children(header_cells),
        )
        .into_any_element()
}
