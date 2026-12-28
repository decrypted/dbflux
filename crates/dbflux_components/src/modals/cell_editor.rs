use crate::actions::{
    CompactEditorText, CopyEditorText, CopyEditorTextCompact, FormatEditorText, ResetDialogSize,
    SaveEdit, ToggleDialogMaximized,
};
use crate::components::json_editor_view::JsonEditorView;
use crate::components::value_format::{
    self, EditedValue, ValueFormat, compact_value, edited_value, format_value,
};
use crate::controls::Button;
use crate::icons::AppIcon;
use crate::modals::{Modal, ResizeEdge};
use crate::tokens::ModalMetrics;
use crate::vim::{VimBinding, VimHost};
use dbflux_core::keymap_types::{Command, ContextId};
use gpui::*;
use gpui_component::input::EditorState;
use serde::{Deserialize, Serialize};
use std::rc::Rc;

/// Size the dialog opens with until the user resizes it.
const DEFAULT_SIZE: Size<Pixels> = Size {
    width: px(720.0),
    height: px(560.0),
};

/// The smallest size a drag leaves the dialog at, unless the window itself
/// is smaller.
const MIN_SIZE: Size<Pixels> = Size {
    width: px(560.0),
    height: px(360.0),
};

/// Share of the window a resized dialog may take.
const MAX_WINDOW_SHARE: f32 = 0.95;

/// Share of the window the maximized dialog takes.
const MAXIMIZED_WINDOW_SHARE: f32 = 0.94;

/// Height the editor keeps when the dialog is made small.
const MIN_EDITOR_HEIGHT: Pixels = px(120.0);

/// Keycaps of the maximize toggle and of Reset size until the keymap is
/// installed (component tests).
const MAXIMIZE_SHORTCUT_FALLBACK: &str = if cfg!(target_os = "macos") {
    "Cmd Shift Enter"
} else {
    "Ctrl Shift Enter"
};
const RESET_SIZE_SHORTCUT_FALLBACK: &str = if cfg!(target_os = "macos") {
    "Cmd Shift Backspace"
} else {
    "Ctrl Shift Backspace"
};

/// Longest line, in bytes, the dialog highlights and wraps. Highlighting and
/// wrap measurement scan a whole line on the UI thread, so a value with a
/// longer line (HTML with an embedded base64 image, a minified document)
/// opens as plain text without wrapping instead of stalling the window.
const LONG_LINE_BYTES: usize = 4_096;

/// Whether `value` has a line the dialog must not highlight or wrap.
fn has_long_line(value: &str) -> bool {
    value.lines().any(|line| line.len() > LONG_LINE_BYTES)
}

/// Editor language and soft wrap for a value about to be shown in `format`.
fn editor_mode(value: &str, format: ValueFormat) -> (&'static str, bool) {
    if has_long_line(value) {
        return (ValueFormat::Text.editor_language(), false);
    }

    (format.editor_language(), true)
}

/// Event emitted when the modal editor saves.
#[derive(Clone)]
pub struct CellEditorSaveEvent {
    pub row: usize,
    pub col: usize,
    pub value: String,
}

/// Event emitted when the modal editor is closed.
#[derive(Clone)]
pub struct CellEditorClosedEvent;

/// Event emitted when Copy or Copy compact put the editor's text on the
/// clipboard, for the host's toast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellEditorCopiedEvent {
    pub compact: bool,
    pub bytes: usize,
}

/// The size of the value editor dialog, shared by every cell editor: the
/// last size the user dragged it to and whether it was maximized.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditorGeometry {
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
}

impl EditorGeometry {
    fn size(self) -> Size<Pixels> {
        size(px(self.width), px(self.height))
    }

    /// Whether a stored value describes a dialog at all.
    fn is_usable(self) -> bool {
        self.width.is_finite() && self.height.is_finite() && self.width > 0.0 && self.height > 0.0
    }
}

/// Persists a new geometry, or forgets the stored one on `None`.
type GeometryStore = Rc<dyn Fn(Option<EditorGeometry>) + 'static>;

/// The remembered geometry for this session, and where it is persisted when
/// a host installed a store.
#[derive(Default)]
struct EditorGeometryGlobal {
    geometry: Option<EditorGeometry>,
    store: Option<GeometryStore>,
}

impl Global for EditorGeometryGlobal {}

/// Persists the editor geometry beyond the session: `load` gives the stored
/// one, read once, and `store` is called with every new size, or with `None`
/// when Reset size drops it. Installing again is a no-op, so every host can
/// call it.
pub fn install_editor_geometry_store(
    load: impl FnOnce() -> Option<EditorGeometry>,
    store: impl Fn(Option<EditorGeometry>) + 'static,
    cx: &mut App,
) {
    let global = cx.default_global::<EditorGeometryGlobal>();
    if global.store.is_some() {
        return;
    }

    if global.geometry.is_none() {
        global.geometry = load().filter(|geometry| geometry.is_usable());
    }
    global.store = Some(Rc::new(store));
}

/// Drops the remembered geometry, so the next editor opens at the default
/// size. The store stays installed and gets the next size the user picks.
pub fn forget_editor_geometry(cx: &mut App) {
    if let Some(global) = cx.try_global::<EditorGeometryGlobal>()
        && global.geometry.is_some()
    {
        cx.global_mut::<EditorGeometryGlobal>().geometry = None;
    }
}

fn remembered_geometry(cx: &App) -> Option<EditorGeometry> {
    cx.try_global::<EditorGeometryGlobal>()
        .and_then(|global| global.geometry)
}

fn remember_geometry(geometry: Option<EditorGeometry>, cx: &mut App) {
    let global = cx.default_global::<EditorGeometryGlobal>();
    global.geometry = geometry;

    if let Some(store) = global.store.clone() {
        store(geometry);
    }
}

/// `size` kept between the minimum and the share of the window a dialog
/// may take. A window smaller than the minimum wins over the minimum.
fn clamp_to_window(size: Size<Pixels>, viewport: Size<Pixels>) -> Size<Pixels> {
    let max_width = viewport.width * MAX_WINDOW_SHARE;
    let max_height = viewport.height * MAX_WINDOW_SHARE;

    Size {
        width: size.width.max(MIN_SIZE.width).min(max_width),
        height: size.height.max(MIN_SIZE.height).min(max_height),
    }
}

/// The size a drag of `edge` from `from` to `to` gives a card that was
/// `start` when it began. The card stays centered, so it grows on both sides
/// and the dragged edge follows the pointer at twice the pointer's offset.
fn dragged_size(
    start: Size<Pixels>,
    edge: ResizeEdge,
    from: Point<Pixels>,
    to: Point<Pixels>,
    viewport: Size<Pixels>,
) -> Size<Pixels> {
    let mut size = start;

    if edge.resizes_width() {
        size.width = start.width + (to.x - from.x) * 2.0;
    }
    if edge.resizes_height() {
        size.height = start.height + (to.y - from.y) * 2.0;
    }

    clamp_to_window(size, viewport)
}

/// A resize drag in progress.
#[derive(Clone, Copy, Debug)]
struct ResizeDrag {
    edge: ResizeEdge,
    from: Point<Pixels>,
    start: Size<Pixels>,
}

/// Modal editor for JSON and long text values.
///
/// A JSON column, and a text cell whose content parses as a JSON object or
/// array or as XML (the same detection as the value panel), open in the
/// structured editor: pretty-printed, highlighted, with a status line and
/// Format and Compact. Saving keeps the stored layout (see
/// [`value_format::edited_value`]).
pub struct CellEditorModal {
    visible: bool,
    row: usize,
    col: usize,
    /// The column holds JSON: text that does not parse is refused rather
    /// than stored as text.
    is_json: bool,
    /// How the dialog reads the value.
    format: ValueFormat,
    /// The cell's value as the dialog received it.
    original_value: String,
    /// The text the dialog opened with, to tell an edited value from one that
    /// was only looked at.
    opened_value: String,
    /// Name and type of the edited column, for the title.
    column: Option<(String, String)>,
    input: Entity<EditorState>,
    focus_handle: FocusHandle,
    validation_error: Option<String>,
    /// Shown when Save was pressed on structured text that no longer parses
    /// in a text column; holds the text it was shown for, which the next Save
    /// stores as typed.
    invalid_warning: Option<(String, String)>,
    /// The size the user gave the dialog, kept for the session.
    size: Size<Pixels>,
    maximized: bool,
    drag: Option<ResizeDrag>,
    /// Identifier kinds the edited column takes, offered as Generate
    /// buttons; empty for a column that takes none.
    generated_id_kinds: Vec<dbflux_core::GeneratedIdKind>,

    /// The size of the area the dialog was last laid out in: the panel that
    /// draws it, which can be much smaller than the window.
    area: Option<Size<Pixels>>,
    vim: VimBinding,
    /// Re-renders on every edit so the JSON status line follows the text.
    _input_observation: Subscription,
}

impl CellEditorModal {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // soft_wrap defaults to true in 0.6.1, so the old explicit builder is gone.
        let input = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(true)
        });
        let input_observation = cx.observe(&input, |this: &mut Self, input, cx| {
            // A warning is about the text it was shown for; an edit retires it.
            let edited = this
                .invalid_warning
                .as_ref()
                .is_some_and(|(text, _)| input.read(cx).value().as_ref() != text.as_str());
            if edited {
                this.invalid_warning = None;
            }
            cx.notify();
        });
        let vim = VimBinding::new(input.clone(), window, cx);

        let mut modal = Self {
            visible: false,
            row: 0,
            col: 0,
            is_json: false,
            format: ValueFormat::Text,
            original_value: String::new(),
            opened_value: String::new(),
            column: None,
            input,
            focus_handle: cx.focus_handle(),
            validation_error: None,
            invalid_warning: None,
            size: DEFAULT_SIZE,
            maximized: false,
            drag: None,
            generated_id_kinds: Vec::new(),
            area: None,
            vim,
            _input_observation: input_observation,
        };

        let input = modal.vim.input_id();
        VimBinding::follow_setting(&mut modal, input, cx);
        modal
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// How the dialog reads the value it holds.
    pub fn format(&self) -> ValueFormat {
        self.format
    }

    /// The text the editor holds.
    pub fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// Whether the dialog fills most of the window.
    pub fn is_maximized(&self) -> bool {
        self.maximized
    }

    /// The size the dialog is drawn at in an area of `viewport`.
    pub fn card_size(&self, viewport: Size<Pixels>) -> Size<Pixels> {
        if self.maximized {
            return Size {
                width: viewport.width * MAXIMIZED_WINDOW_SHARE,
                height: viewport.height * MAXIMIZED_WINDOW_SHARE,
            };
        }

        clamp_to_window(self.size, viewport)
    }

    /// The area the dialog is laid out in, or the window before the first
    /// layout.
    fn area(&self, window: &Window) -> Size<Pixels> {
        self.area.unwrap_or_else(|| window.viewport_size())
    }

    /// Whether the dialog has the size it opens with by default.
    pub fn has_default_size(&self) -> bool {
        !self.maximized && self.size == DEFAULT_SIZE
    }

    /// Opens the editor on a cell. `column` is the column's name and type,
    /// shown in the title ("Edit properties (jsonb)"). `is_json` is for a
    /// JSON column; any other value is read as JSON or XML when it parses as
    /// one.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        &mut self,
        row: usize,
        col: usize,
        value: String,
        is_json: bool,
        column: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.row = row;
        self.col = col;
        self.is_json = is_json;
        self.format = if is_json {
            ValueFormat::Json
        } else {
            value_format::detect_format(&value)
        };
        self.column = column;
        self.visible = true;
        self.validation_error = None;
        self.invalid_warning = None;
        self.drag = None;
        self.generated_id_kinds.clear();

        // Nothing remembered means the default, also after a Reset size in
        // another dialog that this one did not see.
        match remembered_geometry(cx) {
            Some(geometry) => {
                self.size = geometry.size();
                self.maximized = geometry.maximized;
            }
            None => {
                self.size = DEFAULT_SIZE;
                self.maximized = false;
            }
        }

        // Compact JSON or XML is one long line until it is pretty-printed, so
        // the long-line rule looks at the formatted text: only a value that
        // keeps a long line (an embedded base64 image) opens as it is stored.
        let formatted = if self.format.is_structured() && !value.is_empty() {
            format_value(&value, self.format).ok()
        } else {
            None
        };
        let shown = match formatted {
            Some(formatted) if !has_long_line(&formatted) => formatted,
            _ => value.clone(),
        };
        self.original_value = value;

        let (language, soft_wrap) = editor_mode(&shown, self.format);
        self.input.update(cx, |state, cx| {
            // Before the text, so a long value is never highlighted or wrapped
            // under the previous value's mode.
            state.set_highlighter(language, cx);
            state.set_soft_wrap(soft_wrap, window, cx);
            state.set_value(&shown, window, cx);
            state.focus(window, cx);
        });
        // Read back rather than kept from `shown`: the editor may normalize
        // the text it is given, such as its line endings.
        self.opened_value = self.input.read(cx).value().to_string();

        cx.notify();
    }

    /// What Save would store for `edited`: `Ok(None)` when it is no edit,
    /// `Err` with the message the dialog now shows when it is refused or
    /// needs a second Save.
    fn resolve_edit(&mut self, edited: String) -> Result<Option<String>, String> {
        match edited_value(
            &self.original_value,
            &self.opened_value,
            &edited,
            self.format,
        ) {
            EditedValue::Unchanged => Ok(None),
            EditedValue::Write(value) => Ok(Some(value)),
            EditedValue::Invalid { text, error } => {
                if self.is_json {
                    self.validation_error = Some(error.clone());
                    return Err(error);
                }

                if self
                    .invalid_warning
                    .as_ref()
                    .is_some_and(|(warned, _)| *warned == text)
                {
                    return Ok(Some(text));
                }

                let warning = dbflux_i18n::t!(
                    "modals.cell_editor.invalid_warning",
                    format = self.format.label(),
                    error = error
                );
                self.invalid_warning = Some((text, warning.clone()));
                Err(warning)
            }
        }
    }

    /// Hands over the value the dialog holds when it differs from the one it
    /// opened with, and hides the dialog, as Save does.
    ///
    /// For a host that is about to close the document under the dialog, which
    /// stays reachable while it is open. `Ok(None)` when the dialog is closed
    /// or its text is unchanged. A value that Save would not store yet (JSON
    /// that does not parse, or structured text that needs its warning read
    /// first) stays in the open dialog with its message shown, and is
    /// reported as `Err` with that message. No save or close event is
    /// emitted: the host writes the value itself and decides where focus
    /// goes.
    pub fn take_unsaved_edit(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<Option<CellEditorSaveEvent>, String> {
        if !self.visible {
            return Ok(None);
        }

        let edited = self.input.read(cx).value().to_string();
        let value = match self.resolve_edit(edited) {
            Ok(Some(value)) => value,
            Ok(None) => return Ok(None),
            Err(error) => {
                cx.notify();
                return Err(error);
            }
        };

        self.visible = false;
        self.validation_error = None;
        self.invalid_warning = None;
        cx.notify();

        Ok(Some(CellEditorSaveEvent {
            row: self.row,
            col: self.col,
            value,
        }))
    }

    /// Offers a Generate button for each of `kinds`, which the edited column
    /// can store. Called after [`Self::open`], which clears them.
    pub fn set_generated_id_kinds(
        &mut self,
        kinds: Vec<dbflux_core::GeneratedIdKind>,
        cx: &mut Context<Self>,
    ) {
        self.generated_id_kinds = kinds;
        cx.notify();
    }

    /// Replaces the editor's text with a new identifier of `kind`.
    ///
    /// An identifier is plain text: a text cell read as JSON or XML is edited
    /// as text from here on, so Save writes the identifier as it is instead
    /// of warning that it no longer parses.
    fn generate_id(
        &mut self,
        kind: dbflux_core::GeneratedIdKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = kind.generate();
        let to_text = !self.is_json && self.format.is_structured();
        if to_text {
            self.format = ValueFormat::Text;
        }
        let language = self.format.editor_language();
        self.input.update(cx, |state, cx| {
            if to_text {
                state.set_highlighter(language, cx);
            }
            state.set_value(&value, window, cx);
            state.focus(window, cx);
        });
        self.validation_error = None;
        self.invalid_warning = None;
        cx.notify();
    }

    fn render_generate_buttons(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.generated_id_kinds.is_empty() {
            return None;
        }

        let buttons = self
            .generated_id_kinds
            .iter()
            .enumerate()
            .map(|(index, &kind)| {
                crate::controls::Button::new(
                    ("cell-editor-generate", index),
                    dbflux_i18n::t!("modals.cell_editor.generate", kind = kind.label()),
                )
                .ghost()
                .icon(AppIcon::KeyRound)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.generate_id(kind, window, cx);
                }))
            });

        Some(
            div()
                .flex()
                .gap(crate::tokens::Spacing::XS)
                .children(buttons)
                .into_any_element(),
        )
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        let was_visible = self.visible;
        self.visible = false;
        self.validation_error = None;
        self.invalid_warning = None;
        self.drag = None;

        if was_visible {
            cx.emit(CellEditorClosedEvent);
        }

        cx.notify();
    }

    fn save(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let edited = self.input.read(cx).value().to_string();

        match self.resolve_edit(edited) {
            Ok(Some(value)) => {
                cx.emit(CellEditorSaveEvent {
                    row: self.row,
                    col: self.col,
                    value,
                });
                self.close(cx);
            }
            // Nothing changed: Save closes the dialog without an edit.
            Ok(None) => self.close(cx),
            Err(_) => cx.notify(),
        }
    }

    /// Replaces the text with `transform` of it, or shows why it cannot.
    fn transform(
        &mut self,
        transform: fn(&str, ValueFormat) -> Result<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.format.is_structured() {
            return;
        }

        let value = self.input.read(cx).value().to_string();
        match transform(&value, self.format) {
            Ok(next) => {
                self.input.update(cx, |state, cx| {
                    state.set_value(&next, window, cx);
                });
                self.validation_error = None;
            }
            Err(error) => self.validation_error = Some(error),
        }
        cx.notify();
    }

    fn compact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.transform(compact_value, window, cx);
    }

    fn format_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.transform(format_value, window, cx);
    }

    /// Puts the editor's text on the clipboard as it stands, unsaved edits
    /// included, or compacted. Text that does not compact is not copied and
    /// the parse error is shown instead.
    fn copy(&mut self, compact: bool, cx: &mut Context<Self>) {
        let value = self.input.read(cx).value().to_string();

        let text = if compact {
            if !self.format.is_structured() {
                return;
            }
            match compact_value(&value, self.format) {
                Ok(compact) => compact,
                Err(error) => {
                    self.validation_error = Some(error);
                    cx.notify();
                    return;
                }
            }
        } else {
            value
        };

        let bytes = text.len();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        cx.emit(CellEditorCopiedEvent { compact, bytes });
    }

    fn toggle_maximized(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.maximized {
            self.maximized = false;
        } else {
            self.size = self.card_size(self.area(window));
            self.maximized = true;
        }
        self.drag = None;
        self.remember(cx);
        cx.notify();
    }

    /// Back to the size the dialog opens with by default, and forgets the
    /// stored one, so the next dialog opens at the default as well.
    fn reset_size(&mut self, cx: &mut Context<Self>) {
        self.size = DEFAULT_SIZE;
        self.maximized = false;
        self.drag = None;
        remember_geometry(None, cx);
        cx.notify();
    }

    /// Keeps the size of the area the dialog was laid out in. A change
    /// redraws it, since its pixel size is clamped to that area.
    fn set_area(&mut self, area: Size<Pixels>, cx: &mut Context<Self>) {
        if self.area == Some(area) {
            return;
        }
        self.area = Some(area);

        // The area is measured while the window draws, where a notify marks
        // the view without scheduling another frame.
        let entity = cx.entity().downgrade();
        cx.defer(move |cx| {
            entity.update(cx, |_, cx| cx.notify()).ok();
        });
    }

    fn begin_resize(
        &mut self,
        edge: ResizeEdge,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = self.card_size(self.area(window));
        self.size = start;
        self.maximized = false;
        self.drag = Some(ResizeDrag {
            edge,
            from: position,
            start,
        });
        cx.notify();
    }

    fn update_resize(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.drag else {
            return;
        };

        self.size = dragged_size(
            drag.start,
            drag.edge,
            drag.from,
            position,
            self.area(window),
        );
        cx.notify();
    }

    fn finish_resize(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            self.remember(cx);
        }
        cx.notify();
    }

    fn remember(&self, cx: &mut Context<Self>) {
        remember_geometry(
            Some(EditorGeometry {
                width: self.size.width.into(),
                height: self.size.height.into(),
                maximized: self.maximized,
            }),
            cx,
        );
    }

    fn title(&self) -> String {
        let structured_text = !self.is_json && self.format.is_structured();

        match &self.column {
            Some((name, type_name)) => {
                // A text column read as JSON says both: "(TEXT · JSON)".
                let type_name = if structured_text {
                    format!("{type_name} · {}", self.format.label())
                } else {
                    type_name.clone()
                };
                dbflux_i18n::t!(
                    "modals.cell_editor.title_column",
                    column = name,
                    type_name = type_name
                )
            }
            None => match self.format {
                ValueFormat::Json => dbflux_i18n::t!("modals.cell_editor.title_json"),
                ValueFormat::Xml => dbflux_i18n::t!("modals.cell_editor.title_xml"),
                ValueFormat::Text => dbflux_i18n::t!("modals.cell_editor.title_text"),
            },
        }
    }
}

impl VimHost for CellEditorModal {
    fn vim(&self, input: EntityId) -> Option<&VimBinding> {
        self.vim.for_input(input)
    }

    fn vim_mut(&mut self, input: EntityId) -> Option<&mut VimBinding> {
        self.vim.for_input_mut(input)
    }

    /// `<leader> s` runs the dialog's own save, as its primary button does.
    fn vim_dialog_command(
        &mut self,
        _input: EntityId,
        command_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if command_id == Command::SaveQuery.action_id() {
            self.save(window, cx);
        }
    }
}

impl EventEmitter<CellEditorSaveEvent> for CellEditorModal {}
impl EventEmitter<CellEditorClosedEvent> for CellEditorModal {}
impl EventEmitter<CellEditorCopiedEvent> for CellEditorModal {}

/// `label` with the keys that run `command` in the cell editor, for a
/// tooltip: "Maximize (Ctrl Shift Enter)", or the label alone when the user
/// removed the shortcut.
fn with_shortcut(label: &str, command: Command, fallback: &str, cx: &App) -> SharedString {
    match crate::actions::shortcut_label(
        cx,
        ContextId::CellEditorModal.id(),
        command.id(),
        fallback,
    ) {
        Some(keys) => format!("{label} ({keys})").into(),
        None => SharedString::from(label.to_string()),
    }
}

/// Vim's listeners on the editor's container. In Insert mode the modal's
/// Escape (`Cancel`) leaves Insert mode instead of closing, and in Normal
/// mode Enter (`Execute`) moves down instead of reaching the modal.
fn vim_wrapper(element: Div, input: EntityId, cx: &mut Context<CellEditorModal>) -> Div {
    let element = VimBinding::wire(element, input, cx);
    let element = VimBinding::capture_action::<crate::actions::Cancel, _>(element, input, cx);
    VimBinding::capture_action::<crate::actions::Execute, _>(element, input, cx)
}

impl Render for CellEditorModal {
    #[expect(
        clippy::too_many_lines,
        reason = "legacy; split into helpers before extending"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().into_any_element();
        }

        let structured = self.format.is_structured();
        let entity = cx.entity().downgrade();

        let close = {
            let entity = entity.clone();
            move |_window: &mut Window, cx: &mut App| {
                entity.update(cx, |this, cx| this.close(cx)).ok();
            }
        };

        let warning = self
            .invalid_warning
            .as_ref()
            .map(|(_, warning)| warning.clone());

        let copy_compact: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>> = structured
            .then(|| -> Box<dyn Fn(&ClickEvent, &mut Window, &mut App)> {
                Box::new(cx.listener(|this, _, _, cx| this.copy(true, cx)))
            });

        let area = self.area(window);
        let card = self.card_size(area);

        // A dialog squeezed below its minimum by a small panel gives up the
        // editor's minimum height first, so the header and footer stay.
        let min_editor_height = if card.height < MIN_SIZE.height {
            Pixels::ZERO
        } else {
            MIN_EDITOR_HEIGHT
        };

        let mut editor = JsonEditorView::new(
            "cell-editor",
            &self.input,
            cx.listener(|this, _, window, cx| this.save(window, cx)),
            cx.listener(|this, _, _, cx| this.close(cx)),
        )
        .validation_error(self.validation_error.clone())
        .warning(warning)
        .format(self.format)
        .readonly(self.vim.locked(false))
        .below_editor(self.vim.render_indicator(cx))
        .min_editor_height(min_editor_height)
        .copy_buttons(
            cx.listener(|this, _, _, cx| this.copy(false, cx)),
            copy_compact,
        );

        if structured {
            editor = editor.show_format_buttons(
                cx.listener(|this, _, window, cx| this.format_text(window, cx)),
                cx.listener(|this, _, window, cx| this.compact(window, cx)),
            );
        }

        let maximize_label = if self.maximized {
            dbflux_i18n::t!("modals.cell_editor.restore")
        } else {
            dbflux_i18n::t!("modals.cell_editor.maximize")
        };
        let maximize = Button::new("cell-editor-maximize", "")
            .ghost()
            .inline()
            .icon(if self.maximized {
                AppIcon::Minimize2
            } else {
                AppIcon::Maximize2
            })
            .icon_size(ModalMetrics::CLOSE_ICON)
            .icon_only()
            .tooltip(with_shortcut(
                &maximize_label,
                Command::ToggleDialogMaximized,
                MAXIMIZE_SHORTCUT_FALLBACK,
                cx,
            ))
            .aria_label(maximize_label)
            .on_click(cx.listener(|this, _, window, cx| this.toggle_maximized(window, cx)));

        let reset_label = dbflux_i18n::t!("modals.cell_editor.reset_size");
        let reset_size = Button::new("cell-editor-reset-size", "")
            .ghost()
            .inline()
            .icon(AppIcon::RotateCcw)
            .icon_size(ModalMetrics::CLOSE_ICON)
            .icon_only()
            .disabled(self.has_default_size())
            .tooltip(with_shortcut(
                &reset_label,
                Command::ResetDialogSize,
                RESET_SIZE_SHORTCUT_FALLBACK,
                cx,
            ))
            .aria_label(reset_label)
            .on_click(cx.listener(|this, _, _, cx| this.reset_size(cx)));

        let header_actions = div()
            .flex()
            .items_center()
            .gap(ModalMetrics::FOOTER_GAP)
            .child(reset_size)
            .child(maximize);

        let on_start = {
            let entity = entity.clone();
            move |edge, position, window: &mut Window, cx: &mut App| {
                entity
                    .update(cx, |this, cx| this.begin_resize(edge, position, window, cx))
                    .ok();
            }
        };
        let on_move = {
            let entity = entity.clone();
            move |position, window: &mut Window, cx: &mut App| {
                entity
                    .update(cx, |this, cx| this.update_resize(position, window, cx))
                    .ok();
            }
        };
        let on_end = {
            let entity = entity.clone();
            move |_window: &mut Window, cx: &mut App| {
                entity.update(cx, |this, cx| this.finish_resize(cx)).ok();
            }
        };
        let on_title_double_click = {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity
                    .update(cx, |this, cx| this.toggle_maximized(window, cx))
                    .ok();
            }
        };
        let on_area = move |area, _window: &mut Window, cx: &mut App| {
            entity.update(cx, |this, cx| this.set_area(area, cx)).ok();
        };

        let generate = self.render_generate_buttons(cx);

        let mut modal = Modal::new(self.title())
            .id("cell-editor-modal")
            .focus_handle(&self.focus_handle)
            .on_close(close)
            .key_context(ContextId::CellEditorModal.as_gpui_context())
            .icon(AppIcon::Pencil);
        if let Some(buttons) = generate {
            modal = modal.header_extra(buttons);
        }

        // Maximized is a share of the area itself rather than pixels from
        // the last layout, so it fills the panel from the first frame.
        let modal = if self.maximized {
            modal
                .width_fraction(MAXIMIZED_WINDOW_SHARE)
                .height_fraction(MAXIMIZED_WINDOW_SHARE)
        } else {
            modal.width(card.width).height(card.height)
        };

        modal
            .header_actions(header_actions)
            .on_title_double_click(on_title_double_click)
            .on_area(on_area)
            .resizable(self.drag.is_some(), on_start, on_move, on_end)
            .child(
                vim_wrapper(
                    self.vim
                        .leader_scope(div(), cx)
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .on_action(cx.listener(|this, _: &SaveEdit, window, cx| {
                            this.save(window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &CopyEditorText, _, cx| {
                            this.copy(false, cx);
                        }))
                        .on_action(cx.listener(|this, _: &CopyEditorTextCompact, _, cx| {
                            this.copy(true, cx);
                        }))
                        .on_action(cx.listener(|this, _: &FormatEditorText, window, cx| {
                            this.format_text(window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &CompactEditorText, window, cx| {
                            this.compact(window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &ToggleDialogMaximized, window, cx| {
                            this.toggle_maximized(window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &ResetDialogSize, _, cx| {
                            this.reset_size(cx);
                        })),
                    self.vim.input_id(),
                    cx,
                )
                .child(editor.render(cx)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cell_editor_keys_resolve_in_both_locales() {
        let keys = [
            "modals.cell_editor.title_json",
            "modals.cell_editor.title_text",
            "modals.cell_editor.title_column",
            "modals.cell_editor.title_xml",
            "modals.cell_editor.maximize",
            "modals.cell_editor.restore",
            "modals.cell_editor.invalid_warning",
        ];

        for key in keys {
            let en = dbflux_i18n::t!(key, locale = "en");
            let es = dbflux_i18n::t!(key, locale = "es");
            assert!(!en.is_empty() && en != key, "en missing for {key}");
            assert!(!es.is_empty() && es != key, "es missing for {key}");
        }
    }

    #[test]
    fn cell_editor_title_json_diverges_between_locales() {
        let en = dbflux_i18n::t!("modals.cell_editor.title_json", locale = "en");
        let es = dbflux_i18n::t!("modals.cell_editor.title_json", locale = "es");
        assert_ne!(en, es);
    }
}

#[cfg(test)]
mod keyboard_tests {
    // Explicit imports rather than the parent glob: combining `use super::*`
    // with `#[gpui::test]` sends the gpui_macros expansion into unbounded
    // recursion.
    use super::{CellEditorModal, CellEditorSaveEvent};
    use crate::actions::RunCommand;
    use gpui::{
        AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
        Render, SharedString, Styled as _, TestAppContext, Window, div,
    };

    /// Stands in for the document behind the dialog: records every keymap
    /// command that bubbles out of it.
    struct Host {
        modal: Entity<CellEditorModal>,
        commands: Vec<SharedString>,
        saves: usize,
    }

    impl Render for Host {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .on_action(cx.listener(|this, action: &RunCommand, _, _| {
                    this.commands.push(action.command.clone());
                }))
                .child(self.modal.clone())
        }
    }

    fn host(window: &mut Window, cx: &mut Context<Host>) -> Host {
        let modal = cx.new(|cx| CellEditorModal::new(window, cx));
        cx.subscribe(&modal, |host, _, _: &CellEditorSaveEvent, _| {
            host.saves += 1
        })
        .detach();

        Host {
            modal,
            commands: Vec::new(),
            saves: 0,
        }
    }

    /// A generated identifier replaces a text cell's JSON, and Save writes it
    /// at once: the identifier is text, not JSON that no longer parses.
    #[gpui::test]
    fn a_generated_id_in_a_text_cell_read_as_json_saves_at_once(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);

        let (host, window) = cx.add_window_view(host);
        let modal = window.update(|_, cx| host.read(cx).modal.clone());

        window.update(|window, cx| {
            modal.update(cx, |modal, cx| {
                modal.open(0, 0, "{\"a\":1}".to_string(), false, None, window, cx);
                modal.set_generated_id_kinds(vec![dbflux_core::GeneratedIdKind::UuidV4], cx);
                modal.generate_id(dbflux_core::GeneratedIdKind::UuidV4, window, cx);
                modal.save(window, cx);
            });
        });
        window.run_until_parked();

        assert_eq!(window.update(|_, cx| host.read(cx).saves), 1);
        assert!(!window.update(|_, cx| modal.read(cx).is_visible()));
    }

    #[gpui::test]
    fn escape_closes_the_cell_editor(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::modals::modal::install_modal_seams(cx);
            // The escape binding the app keymap gives the cell editor (see
            // the cell editor layer in `dbflux_ui_base::keymap`).
            cx.bind_keys([gpui::KeyBinding::new(
                "escape",
                crate::actions::Cancel,
                Some(dbflux_core::keymap_types::ContextId::CellEditorModal.as_gpui_context()),
            )]);
        });

        let (host, window) = cx.add_window_view(host);
        let modal = window.update(|_, cx| host.read(cx).modal.clone());

        window.update(|window, cx| {
            modal.update(cx, |modal, cx| {
                modal.open(0, 0, "{\"a\": 1}".to_string(), true, None, window, cx);
            });
        });
        window.run_until_parked();
        assert!(window.update(|_, cx| modal.read(cx).is_visible()));

        window.simulate_keystrokes("escape");

        assert!(
            !window.update(|_, cx| modal.read(cx).is_visible()),
            "Escape closes the editor through its own key context"
        );
    }

    /// Opening the editor puts the keyboard in its text buffer: text typed
    /// through the window reaches the editor without a click first, and
    /// Escape still closes the dialog from there.
    #[gpui::test]
    fn typing_right_after_opening_reaches_the_editor(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::modals::modal::install_modal_seams(cx);
            cx.bind_keys([gpui::KeyBinding::new(
                "escape",
                crate::actions::Cancel,
                Some(dbflux_core::keymap_types::ContextId::CellEditorModal.as_gpui_context()),
            )]);
        });

        let (host, window) = cx.add_window_view(host);
        let modal = window.update(|_, cx| host.read(cx).modal.clone());

        window.update(|window, cx| {
            modal.update(cx, |modal, cx| {
                modal.open(0, 0, String::new(), false, None, window, cx);
            });
        });
        window.update(|window, _| window.refresh());
        window.run_until_parked();

        window.simulate_input("typed");
        window.run_until_parked();

        let value = window.update(|_, cx| modal.read(cx).input.read(cx).value().to_string());
        assert_eq!(value, "typed", "typing reaches the editor without a click");

        window.simulate_keystrokes("escape");

        assert!(
            !window.update(|_, cx| modal.read(cx).is_visible()),
            "Escape closes the editor while its buffer has focus"
        );
    }

    /// The save shortcut still reaches the dialog while its buffer has focus.
    #[gpui::test]
    fn the_save_shortcut_saves_from_the_focused_editor(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::modals::modal::install_modal_seams(cx);
            cx.bind_keys([gpui::KeyBinding::new(
                "ctrl-s",
                crate::actions::SaveEdit,
                Some(dbflux_core::keymap_types::ContextId::CellEditorModal.as_gpui_context()),
            )]);
        });

        let (host, window) = cx.add_window_view(host);
        let modal = window.update(|_, cx| host.read(cx).modal.clone());

        let saved = std::rc::Rc::new(std::cell::RefCell::new(None::<String>));
        let _subscription = window.update(|_, cx| {
            let saved = saved.clone();
            cx.subscribe(&modal, move |_, event: &super::CellEditorSaveEvent, _| {
                *saved.borrow_mut() = Some(event.value.clone());
            })
        });

        window.update(|window, cx| {
            modal.update(cx, |modal, cx| {
                modal.open(0, 0, String::new(), false, None, window, cx);
            });
        });
        window.update(|window, _| window.refresh());
        window.run_until_parked();

        window.simulate_input("typed");
        window.simulate_keystrokes("ctrl-s");
        window.run_until_parked();

        assert_eq!(saved.borrow().as_deref(), Some("typed"));
        assert!(!window.update(|_, cx| modal.read(cx).is_visible()));
    }

    /// Opens the cell editor with the app's modal bindings for Escape and
    /// Enter and the leader sequences `space s` (Save) and `space r` (Run
    /// query), Vim mode set to `vim`, and the keyboard in the editor.
    fn open_with_vim<'a>(
        cx: &'a mut TestAppContext,
        vim: bool,
        value: &str,
    ) -> (
        Entity<Host>,
        Entity<CellEditorModal>,
        &'a mut gpui::VisualTestContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::modals::modal::install_modal_seams(cx);
            crate::actions::record_last_keystroke(cx);
            crate::vim::set_vim_enabled(cx, vim);
            let context = dbflux_core::keymap_types::ContextId::CellEditorModal.as_gpui_context();
            let leader = dbflux_core::keymap_types::ContextId::VimNormal.default_predicate();
            cx.bind_keys([
                gpui::KeyBinding::new("escape", crate::actions::Cancel, Some(context)),
                gpui::KeyBinding::new("enter", crate::actions::Execute, Some("Modal")),
                gpui::KeyBinding::new(
                    "space s",
                    crate::vim::LeaderCommand::new("save_query"),
                    Some(leader),
                ),
                gpui::KeyBinding::new(
                    "space r",
                    crate::vim::LeaderCommand::new("run_query"),
                    Some(leader),
                ),
            ]);
        });

        let (host, window) = cx.add_window_view(host);
        let modal = window.update(|_, cx| host.read(cx).modal.clone());
        let value = value.to_string();

        window.update(|window, cx| {
            modal.update(cx, |modal, cx| {
                modal.open(0, 0, value, false, None, window, cx);
            });
        });
        window.run_until_parked();

        (host, modal, window)
    }

    fn text_and_cursor(
        modal: &Entity<CellEditorModal>,
        window: &mut gpui::VisualTestContext,
    ) -> (String, usize) {
        window.update(|_, cx| {
            let state = modal.read(cx).input.read(cx);
            (state.value().to_string(), state.cursor())
        })
    }

    /// With Vim mode on, the first Escape leaves Insert mode and keeps the
    /// editor open, the second closes it; Enter in Normal mode moves down.
    #[gpui::test]
    fn vim_mode_edits_the_cell_and_escape_steps_out(cx: &mut TestAppContext) {
        let (_host, modal, window) = open_with_vim(cx, true, "ab\ncd");

        window.simulate_keystrokes("enter");
        window.run_until_parked();
        assert_eq!(text_and_cursor(&modal, window), ("ab\ncd".into(), 3));

        window.simulate_keystrokes("i");
        window.simulate_input("X");
        window.simulate_keystrokes("escape");
        window.run_until_parked();
        assert_eq!(text_and_cursor(&modal, window).0, "ab\nXcd");
        assert!(
            window.update(|_, cx| modal.read(cx).is_visible()),
            "the first Escape only leaves Insert mode"
        );

        window.simulate_keystrokes("escape");
        window.run_until_parked();
        assert!(!window.update(|_, cx| modal.read(cx).is_visible()));
    }

    /// With Vim mode off, keys type and one Escape closes, as before.
    #[gpui::test]
    fn without_vim_mode_escape_closes_at_once(cx: &mut TestAppContext) {
        let (_host, modal, window) = open_with_vim(cx, false, "ab");

        window.simulate_input("j");
        window.simulate_keystrokes("escape");
        window.run_until_parked();

        assert_eq!(text_and_cursor(&modal, window).0, "jab");
        assert!(!window.update(|_, cx| modal.read(cx).is_visible()));
    }

    /// `<leader> s` in Normal mode saves through the dialog's own save and
    /// closes it; nothing reaches the document behind the dialog.
    #[gpui::test]
    fn leader_s_saves_the_cell_through_the_dialog(cx: &mut TestAppContext) {
        let (host, modal, window) = open_with_vim(cx, true, "ab");
        // Normal mode locks the buffer against typing, not against the host.
        window.update(|window, cx| {
            modal.update(cx, |modal, cx| {
                modal
                    .input
                    .update(cx, |input, cx| input.set_value("abc", window, cx));
            });
        });

        window.simulate_keystrokes("space s");
        window.run_until_parked();

        assert_eq!(window.update(|_, cx| host.read(cx).saves), 1);
        assert!(!window.update(|_, cx| modal.read(cx).is_visible()));
        assert!(
            window.update(|_, cx| host.read(cx).commands.is_empty()),
            "Save never reaches the document behind the dialog"
        );
    }

    /// A leader command with no meaning in the dialog (run the query) does
    /// nothing: the dialog stays open with its text, no key reaches Vim, and
    /// nothing reaches the document behind it.
    #[gpui::test]
    fn leader_r_does_nothing_in_the_dialog(cx: &mut TestAppContext) {
        let (host, modal, window) = open_with_vim(cx, true, "ab");

        window.simulate_keystrokes("space r");
        window.run_until_parked();

        assert!(window.update(|_, cx| modal.read(cx).is_visible()));
        assert_eq!(text_and_cursor(&modal, window), ("ab".into(), 0));
        assert_eq!(window.update(|_, cx| host.read(cx).saves), 0);
        assert!(
            window.update(|_, cx| host.read(cx).commands.is_empty()),
            "Run query never reaches the document behind the dialog"
        );
    }

    /// Opens the dialog on `value` in a host window and replaces its text
    /// with `edited`, as typing would.
    fn open_and_edit<'a>(
        cx: &'a mut TestAppContext,
        value: &str,
        is_json: bool,
        edited: Option<&str>,
    ) -> (
        Entity<Host>,
        Entity<CellEditorModal>,
        &'a mut gpui::VisualTestContext,
    ) {
        cx.update(gpui_component::init);

        let (host, window) = cx.add_window_view(host);
        let modal = window.update(|_, cx| host.read(cx).modal.clone());
        let value = value.to_string();

        window.update(|window, cx| {
            modal.update(cx, |modal, cx| {
                modal.open(2, 1, value, is_json, None, window, cx);
            });
        });

        if let Some(edited) = edited {
            window.update(|window, cx| {
                modal.update(cx, |modal, cx| {
                    modal
                        .input
                        .update(cx, |input, cx| input.set_value(edited, window, cx));
                });
            });
        }
        window.run_until_parked();

        (host, modal, window)
    }

    /// An edited value is handed over and the dialog hides, without a save
    /// event: the host writes the value itself.
    #[gpui::test]
    fn an_edited_value_is_handed_over_for_a_close(cx: &mut TestAppContext) {
        let (host, modal, window) = open_and_edit(cx, "old", false, Some("new"));

        let taken =
            window.update(|_, cx| modal.update(cx, |modal, cx| modal.take_unsaved_edit(cx)));
        window.run_until_parked();

        let edit = taken
            .expect("a text value is always valid")
            .expect("an edited value is handed over");
        assert_eq!((edit.row, edit.col, edit.value.as_str()), (2, 1, "new"));
        assert!(!window.update(|_, cx| modal.read(cx).is_visible()));
        assert_eq!(
            window.update(|_, cx| host.read(cx).saves),
            0,
            "the hand-over emits no save event"
        );
    }

    /// A value that was only looked at is not an edit.
    #[gpui::test]
    fn an_unchanged_value_is_not_handed_over(cx: &mut TestAppContext) {
        let (_host, modal, window) = open_and_edit(cx, "{\"a\":1}", true, None);

        let taken =
            window.update(|_, cx| modal.update(cx, |modal, cx| modal.take_unsaved_edit(cx)));

        assert_eq!(taken.map(|edit| edit.map(|edit| edit.value)), Ok(None));
        assert!(
            window.update(|_, cx| modal.read(cx).is_visible()),
            "the dialog stays as it is"
        );
    }

    /// A JSON value that does not parse stays in the dialog with its error.
    #[gpui::test]
    fn an_invalid_json_value_stays_in_the_dialog(cx: &mut TestAppContext) {
        let (_host, modal, window) = open_and_edit(cx, "{\"a\":1}", true, Some("{\"a\":"));

        let taken =
            window.update(|_, cx| modal.update(cx, |modal, cx| modal.take_unsaved_edit(cx)));

        assert!(taken.is_err(), "an invalid value is refused");
        let (visible, has_error) = window.update(|_, cx| {
            let modal = modal.read(cx);
            (modal.is_visible(), modal.validation_error.is_some())
        });
        assert!(visible, "the dialog keeps the value");
        assert!(has_error, "the dialog shows why");
    }

    fn language_and_wrap(
        modal: &Entity<CellEditorModal>,
        window: &mut gpui::VisualTestContext,
    ) -> (String, bool) {
        window.update(|_, cx| {
            let state = modal.read(cx).input.read(cx);
            (state.language_name().to_string(), state.is_soft_wrap())
        })
    }

    fn reopen(
        modal: &Entity<CellEditorModal>,
        window: &mut gpui::VisualTestContext,
        value: &str,
        is_json: bool,
    ) {
        let value = value.to_string();
        window.update(|window, cx| {
            modal.update(cx, |modal, cx| {
                modal.open(0, 0, value, is_json, None, window, cx);
            });
        });
        window.run_until_parked();
    }

    /// HTML with an embedded base64 image is one very long line: it opens as
    /// plain text without wrapping, so the dialog does not stall on
    /// highlighting and measuring that line.
    #[gpui::test]
    fn a_value_with_a_very_long_line_opens_as_plain_text_without_wrapping(cx: &mut TestAppContext) {
        let html = format!(
            "<p>photo</p><img src=\"data:image/png;base64,{}\">",
            "iVBORw0KGgo".repeat(2_000)
        );
        let (_host, modal, window) = open_and_edit(cx, &html, false, None);

        assert_eq!(language_and_wrap(&modal, window), ("text".into(), false));
        assert_eq!(
            text_and_cursor(&modal, window).0,
            html,
            "the value is intact"
        );
    }

    /// A long line counts per line, not per value: many short lines keep the
    /// usual editor.
    #[gpui::test]
    fn a_long_value_made_of_short_lines_keeps_wrapping(cx: &mut TestAppContext) {
        let text = "a short line of text\n".repeat(2_000);
        let (_host, modal, window) = open_and_edit(cx, &text, false, None);

        assert_eq!(language_and_wrap(&modal, window), ("text".into(), true));
    }

    /// A text value is not highlighted as JSON.
    #[gpui::test]
    fn a_text_value_is_not_highlighted_as_json(cx: &mut TestAppContext) {
        let (_host, modal, window) = open_and_edit(cx, "plain words", false, None);

        assert_eq!(language_and_wrap(&modal, window), ("text".into(), true));
    }

    /// A JSON value keeps JSON highlighting and wrapping, also after the
    /// shared dialog showed a value in plain mode.
    #[gpui::test]
    fn a_json_value_keeps_highlighting_after_a_plain_value(cx: &mut TestAppContext) {
        let long_line = "x".repeat(20_000);
        let (_host, modal, window) = open_and_edit(cx, &long_line, false, None);
        assert_eq!(language_and_wrap(&modal, window), ("text".into(), false));

        reopen(&modal, window, "{\"a\":1}", true);

        assert_eq!(language_and_wrap(&modal, window), ("json".into(), true));
    }

    /// A closed dialog holds nothing.
    #[gpui::test]
    fn a_closed_dialog_hands_over_nothing(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (host, window) = cx.add_window_view(host);
        let modal = window.update(|_, cx| host.read(cx).modal.clone());

        let taken =
            window.update(|_, cx| modal.update(cx, |modal, cx| modal.take_unsaved_edit(cx)));

        assert_eq!(taken.map(|edit| edit.map(|edit| edit.value)), Ok(None));
    }
}

#[cfg(test)]
mod structured_text_tests {
    // Explicit imports rather than the parent glob: combining `use super::*`
    // with `#[gpui::test]` sends the gpui_macros expansion into unbounded
    // recursion.
    use super::{
        CellEditorCopiedEvent, CellEditorModal, CellEditorSaveEvent, DEFAULT_SIZE, EditorGeometry,
        MIN_SIZE, forget_editor_geometry, install_editor_geometry_store,
    };
    use crate::actions;
    use crate::components::value_format::{ValueFormat, format_value};
    use dbflux_core::keymap_types::ContextId;
    use gpui::{
        AppContext as _, Context, Entity, IntoElement, Modifiers, MouseButton, ParentElement as _,
        Pixels, Point, Render, Size, Styled as _, TestAppContext, VisualTestContext, Window, div,
        point, px, size,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    /// The API response of the issue, stored compact in a TEXT column.
    const RAW_RESULT: &str = r#"{"success":true,"msg":"ok","data":{"partner_user_id":"u-81","balances":[{"currency":"USDT","amount":"2725.8328350479","usd":2312.64496440},{"currency":"BTC","amount":"0.00010000","usd":1e2}]}}"#;

    const WINDOW: Size<Pixels> = Size {
        width: px(1600.0),
        height: px(1000.0),
    };

    struct Host {
        modal: Entity<CellEditorModal>,
        saved: Vec<String>,
        copied: Vec<CellEditorCopiedEvent>,
    }

    impl Render for Host {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.modal.clone())
        }
    }

    fn host(window: &mut Window, cx: &mut Context<Host>) -> Host {
        let modal = cx.new(|cx| CellEditorModal::new(window, cx));
        cx.subscribe(&modal, |host, _, event: &CellEditorSaveEvent, _| {
            host.saved.push(event.value.clone());
        })
        .detach();
        cx.subscribe(&modal, |host, _, event: &CellEditorCopiedEvent, _| {
            host.copied.push(event.clone());
        })
        .detach();

        Host {
            modal,
            saved: Vec::new(),
            copied: Vec::new(),
        }
    }

    /// The cell editor keys of the app keymap (the cell editor layer).
    fn bind_keys(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            // No entrance animation, so the card sits in its final place on
            // the first frame and clicks and drags land where they aim.
            cx.set_reduce_motion(true);
            let context = Some(ContextId::CellEditorModal.as_gpui_context());
            cx.bind_keys([
                gpui::KeyBinding::new("escape", actions::Cancel, context),
                gpui::KeyBinding::new("ctrl-s", actions::SaveEdit, context),
                gpui::KeyBinding::new("ctrl-shift-k", actions::CopyEditorText, context),
                gpui::KeyBinding::new("ctrl-shift-h", actions::CopyEditorTextCompact, context),
                gpui::KeyBinding::new("ctrl-shift-u", actions::FormatEditorText, context),
                gpui::KeyBinding::new("ctrl-shift-j", actions::CompactEditorText, context),
                gpui::KeyBinding::new("ctrl-shift-enter", actions::ToggleDialogMaximized, context),
                gpui::KeyBinding::new("ctrl-shift-backspace", actions::ResetDialogSize, context),
            ]);
        });
    }

    /// Opens a cell of a text column `raw_result (TEXT)` holding `value`.
    fn open_text_cell<'a>(
        cx: &'a mut TestAppContext,
        value: &str,
    ) -> (
        Entity<Host>,
        Entity<CellEditorModal>,
        &'a mut VisualTestContext,
    ) {
        bind_keys(cx);

        let (host, window) = cx.add_window_view(host);
        window.simulate_resize(WINDOW);
        let modal = window.update(|_, cx| host.read(cx).modal.clone());
        let value = value.to_string();

        window.update(|window, cx| {
            modal.update(cx, |modal, cx| {
                modal.open(
                    3,
                    1,
                    value,
                    false,
                    Some(("raw_result".to_string(), "TEXT".to_string())),
                    window,
                    cx,
                );
            });
        });
        window.run_until_parked();

        (host, modal, window)
    }

    fn set_text(modal: &Entity<CellEditorModal>, window: &mut VisualTestContext, text: &str) {
        window.update(|window, cx| {
            modal.update(cx, |modal, cx| {
                modal
                    .input
                    .update(cx, |input, cx| input.set_value(text, window, cx));
            });
        });
        window.run_until_parked();
    }

    fn text(modal: &Entity<CellEditorModal>, window: &mut VisualTestContext) -> String {
        window.update(|_, cx| modal.read(cx).text(cx))
    }

    fn pretty() -> String {
        format_value(RAW_RESULT, ValueFormat::Json).expect("valid json")
    }

    fn clipboard(window: &mut VisualTestContext) -> Option<String> {
        window
            .read_from_clipboard()
            .and_then(|item| item.text().map(|text| text.to_string()))
    }

    #[gpui::test]
    fn a_compact_json_text_cell_opens_pretty_in_the_json_editor(cx: &mut TestAppContext) {
        let (_host, modal, window) = open_text_cell(cx, RAW_RESULT);

        let (format, title, language) = window.update(|_, cx| {
            let modal = modal.read(cx);
            (
                modal.format(),
                modal.title(),
                modal.input.read(cx).language_name().to_string(),
            )
        });

        assert_eq!(format, ValueFormat::Json);
        assert_eq!(text(&modal, window), pretty());
        assert!(text(&modal, window).lines().count() > 10);
        assert_eq!(language, "json");
        assert!(title.contains("TEXT · JSON"), "{title}");
    }

    #[gpui::test]
    fn saving_an_untouched_value_writes_nothing(cx: &mut TestAppContext) {
        let (host, modal, window) = open_text_cell(cx, RAW_RESULT);

        window.simulate_keystrokes("ctrl-s");
        window.run_until_parked();

        assert!(window.update(|_, cx| host.read(cx).saved.is_empty()));
        assert!(!window.update(|_, cx| modal.read(cx).is_visible()));
    }

    #[gpui::test]
    fn an_edit_saves_compact_text_with_every_other_token_kept(cx: &mut TestAppContext) {
        let (host, modal, window) = open_text_cell(cx, RAW_RESULT);
        set_text(&modal, window, &pretty().replace("\"u-81\"", "\"u-82\""));

        window.simulate_keystrokes("ctrl-s");
        window.run_until_parked();

        let saved = window.update(|_, cx| host.read(cx).saved.clone());
        assert_eq!(saved, vec![RAW_RESULT.replace("\"u-81\"", "\"u-82\"")]);
    }

    #[gpui::test]
    fn invalid_json_is_saved_as_typed_after_a_warning(cx: &mut TestAppContext) {
        let (host, modal, window) = open_text_cell(cx, RAW_RESULT);
        let broken = pretty().replacen('}', "", 1);
        set_text(&modal, window, &broken);

        window.simulate_keystrokes("ctrl-s");
        window.run_until_parked();

        let (saved, visible, warned) = window.update(|_, cx| {
            let modal = modal.read(cx);
            (
                host.read(cx).saved.clone(),
                modal.is_visible(),
                modal.invalid_warning.is_some(),
            )
        });
        assert!(saved.is_empty(), "the first Save only warns");
        assert!(visible);
        assert!(warned, "the warning is shown before anything is saved");

        window.simulate_keystrokes("ctrl-s");
        window.run_until_parked();

        assert_eq!(
            window.update(|_, cx| host.read(cx).saved.clone()),
            vec![broken]
        );
        assert!(!window.update(|_, cx| modal.read(cx).is_visible()));
    }

    #[gpui::test]
    fn an_edit_after_the_warning_needs_a_new_warning(cx: &mut TestAppContext) {
        let (host, modal, window) = open_text_cell(cx, RAW_RESULT);
        set_text(&modal, window, "{\"a\":");
        window.simulate_keystrokes("ctrl-s");
        window.run_until_parked();

        set_text(&modal, window, "{\"a\":[");
        assert!(window.update(|_, cx| modal.read(cx).invalid_warning.is_none()));

        window.simulate_keystrokes("ctrl-s");
        window.run_until_parked();
        assert!(window.update(|_, cx| host.read(cx).saved.is_empty()));
    }

    #[gpui::test]
    fn plain_text_opens_and_saves_unchanged(cx: &mut TestAppContext) {
        let note = "{not json, just a note";
        let (host, modal, window) = open_text_cell(cx, note);

        assert_eq!(
            window.update(|_, cx| modal.read(cx).format()),
            ValueFormat::Text
        );
        assert_eq!(text(&modal, window), note);
        assert_eq!(
            window.update(|_, cx| modal.read(cx).title()),
            dbflux_i18n::t!(
                "modals.cell_editor.title_column",
                column = "raw_result",
                type_name = "TEXT"
            )
        );

        set_text(&modal, window, "edited  note ");
        window.simulate_keystrokes("ctrl-s");
        window.run_until_parked();

        assert_eq!(
            window.update(|_, cx| host.read(cx).saved.clone()),
            vec!["edited  note ".to_string()]
        );
    }

    #[gpui::test]
    fn bare_json_scalars_stay_plain_text(cx: &mut TestAppContext) {
        let (_host, modal, window) = open_text_cell(cx, "2312.64496440");

        assert_eq!(
            window.update(|_, cx| modal.read(cx).format()),
            ValueFormat::Text
        );
        assert_eq!(text(&modal, window), "2312.64496440");
    }

    #[gpui::test]
    fn copy_puts_the_shown_text_on_the_clipboard(cx: &mut TestAppContext) {
        let (host, modal, window) = open_text_cell(cx, RAW_RESULT);
        let edited = pretty().replace("\"ok\"", "\"edited\"");
        set_text(&modal, window, &edited);

        window.simulate_keystrokes("ctrl-shift-k");
        window.run_until_parked();

        assert_eq!(clipboard(window), Some(edited.clone()));
        assert_eq!(
            window.update(|_, cx| host.read(cx).copied.clone()),
            vec![CellEditorCopiedEvent {
                compact: false,
                bytes: edited.len(),
            }]
        );
        assert!(
            window.update(|_, cx| modal.read(cx).is_visible()),
            "copying keeps the dialog open"
        );
    }

    #[gpui::test]
    fn copy_compact_copies_compact_json(cx: &mut TestAppContext) {
        let (host, _modal, window) = open_text_cell(cx, RAW_RESULT);

        window.simulate_keystrokes("ctrl-shift-h");
        window.run_until_parked();

        assert_eq!(clipboard(window).as_deref(), Some(RAW_RESULT));
        assert!(window.update(|_, cx| {
            host.read(cx)
                .copied
                .first()
                .is_some_and(|copy| copy.compact)
        }));
    }

    #[gpui::test]
    fn ctrl_c_with_a_selection_copies_only_the_selection(cx: &mut TestAppContext) {
        let (host, modal, window) = open_text_cell(cx, RAW_RESULT);
        window.update(|_, cx| {
            modal.update(cx, |modal, cx| {
                modal
                    .input
                    .update(cx, |input, cx| input.set_selected_range(4..13, cx));
            });
        });
        window.run_until_parked();

        window.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-c"
        });
        window.run_until_parked();

        assert_eq!(clipboard(window).as_deref(), Some("\"success\""));
        assert!(window.update(|_, cx| host.read(cx).copied.is_empty()));
    }

    #[gpui::test]
    fn format_and_compact_rewrite_only_the_layout(cx: &mut TestAppContext) {
        let (_host, modal, window) = open_text_cell(cx, RAW_RESULT);

        window.simulate_keystrokes("ctrl-shift-j");
        window.run_until_parked();
        assert_eq!(text(&modal, window), RAW_RESULT);

        window.simulate_keystrokes("ctrl-shift-u");
        window.run_until_parked();
        assert_eq!(text(&modal, window), pretty());
    }

    /// The card is centered in the window: the point just inside its
    /// bottom-right corner.
    fn corner_of(card: Size<Pixels>) -> Point<Pixels> {
        point(
            (WINDOW.width + card.width) / 2.0 - px(3.0),
            (WINDOW.height + card.height) / 2.0 - px(3.0),
        )
    }

    fn card(modal: &Entity<CellEditorModal>, window: &mut VisualTestContext) -> Size<Pixels> {
        window.update(|_, cx| modal.read(cx).card_size(WINDOW))
    }

    fn editor_width(modal: &Entity<CellEditorModal>, window: &mut VisualTestContext) -> Pixels {
        window.update(|_, cx| modal.read(cx).input.read(cx).input_bounds().size.width)
    }

    fn drag(window: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
        window.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        window.run_until_parked();
        window.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        window.run_until_parked();
        window.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        window.run_until_parked();
    }

    #[gpui::test]
    fn dragging_the_corner_resizes_the_editor_down_to_a_minimum(cx: &mut TestAppContext) {
        let (_host, modal, window) = open_text_cell(cx, RAW_RESULT);
        let start = card(&modal, window);
        assert_eq!(start, DEFAULT_SIZE);
        let editor_before = editor_width(&modal, window);

        let from = corner_of(start);
        drag(window, from, point(from.x + px(100.0), from.y + px(50.0)));

        assert_eq!(
            card(&modal, window),
            size(start.width + px(200.0), start.height + px(100.0)),
            "the centered card grows on both sides"
        );
        assert!(
            editor_width(&modal, window) > editor_before,
            "the editor grows with the card"
        );

        let from = corner_of(card(&modal, window));
        drag(window, from, point(px(0.0), px(0.0)));
        assert_eq!(card(&modal, window), MIN_SIZE);
    }

    #[gpui::test]
    fn maximize_toggles_and_restores_the_size(cx: &mut TestAppContext) {
        let (_host, modal, window) = open_text_cell(cx, RAW_RESULT);

        window.simulate_keystrokes("ctrl-shift-enter");
        window.run_until_parked();
        let maximized = card(&modal, window);
        assert!(window.update(|_, cx| modal.read(cx).is_maximized()));
        assert!(maximized.width > WINDOW.width * 0.9, "{maximized:?}");
        assert!(maximized.height > WINDOW.height * 0.9, "{maximized:?}");

        window.simulate_keystrokes("ctrl-shift-enter");
        window.run_until_parked();
        assert!(!window.update(|_, cx| modal.read(cx).is_maximized()));
        assert_eq!(card(&modal, window), DEFAULT_SIZE);
    }

    #[gpui::test]
    fn the_next_editor_opens_at_the_remembered_size(cx: &mut TestAppContext) {
        let stored = Rc::new(RefCell::new(Vec::<Option<EditorGeometry>>::new()));
        let store = stored.clone();
        cx.update(|cx| {
            install_editor_geometry_store(
                || None,
                move |geometry| store.borrow_mut().push(geometry),
                cx,
            )
        });

        let (_host, modal, window) = open_text_cell(cx, RAW_RESULT);
        let from = corner_of(card(&modal, window));
        drag(window, from, point(from.x + px(60.0), from.y + px(40.0)));
        let resized = card(&modal, window);
        window.simulate_keystrokes("escape");
        window.run_until_parked();

        assert_eq!(
            stored.borrow().last().copied().flatten(),
            Some(EditorGeometry {
                width: resized.width.into(),
                height: resized.height.into(),
                maximized: false,
            }),
            "the store gets the new size"
        );

        let other = window.update(|window, cx| cx.new(|cx| CellEditorModal::new(window, cx)));
        window.update(|window, cx| {
            other.update(cx, |modal, cx| {
                modal.open(0, 0, "x".to_string(), false, None, window, cx);
            });
        });

        assert_eq!(card(&other, window), resized);
    }

    #[gpui::test]
    fn a_stored_size_is_used_from_the_first_open(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install_editor_geometry_store(
                || {
                    Some(EditorGeometry {
                        width: 900.0,
                        height: 700.0,
                        maximized: false,
                    })
                },
                |_| {},
                cx,
            )
        });

        let (_host, modal, window) = open_text_cell(cx, RAW_RESULT);
        assert_eq!(card(&modal, window), size(px(900.0), px(700.0)));
    }

    #[gpui::test]
    fn a_forgotten_size_opens_the_next_editor_at_the_default(cx: &mut TestAppContext) {
        cx.update(|cx| {
            install_editor_geometry_store(
                || {
                    Some(EditorGeometry {
                        width: 900.0,
                        height: 700.0,
                        maximized: true,
                    })
                },
                |_| {},
                cx,
            )
        });
        cx.update(forget_editor_geometry);

        let (_host, modal, window) = open_text_cell(cx, RAW_RESULT);
        assert!(!window.update(|_, cx| modal.read(cx).is_maximized()));
        assert_eq!(card(&modal, window), DEFAULT_SIZE);
    }
}

/// The dialog in a panel smaller than the window, as the results grid draws
/// it: its header and footer stay inside at every size, whatever the length
/// of the value.
#[cfg(test)]
mod layout_tests {
    use super::{
        CellEditorModal, DEFAULT_SIZE, EditorGeometry, MAXIMIZED_WINDOW_SHARE,
        install_editor_geometry_store, remembered_geometry,
    };
    use crate::accessibility::FrameCapture;
    use crate::actions;
    use dbflux_core::keymap_types::ContextId;
    use gpui::{
        AccessibilityFrame, AppContext as _, Bounds, Context, Entity, IntoElement, Modifiers,
        MouseButton, MouseDownEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render, Size,
        Styled as _, TestAppContext, VisualTestContext, Window, div, point, px, size,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    const WINDOW: Size<Pixels> = Size {
        width: px(1600.0),
        height: px(1000.0),
    };

    /// The results panel: lower than the dialog's default height, so a card
    /// sized from the window, or the default card, overflows it.
    const PANEL: Bounds<Pixels> = Bounds {
        origin: Point {
            x: px(300.0),
            y: px(420.0),
        },
        size: Size {
            width: px(1100.0),
            height: px(500.0),
        },
    };

    /// The header and footer controls that must stay reachable.
    const CHROME: [&str; 4] = [
        "cell-editor-maximize",
        "modal-close",
        "cell-editor-cancel",
        "cell-editor-save",
    ];

    struct PanelHost {
        modal: Entity<CellEditorModal>,
    }

    impl Render for PanelHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().relative().child(
                div()
                    .absolute()
                    .left(PANEL.origin.x)
                    .top(PANEL.origin.y)
                    .w(PANEL.size.width)
                    .h(PANEL.size.height)
                    .child(self.modal.clone()),
            )
        }
    }

    fn bind_keys(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            // No entrance animation, so the card sits in its final place on
            // the first frame and clicks and drags land where they aim.
            cx.set_reduce_motion(true);
            let context = Some(ContextId::CellEditorModal.as_gpui_context());
            cx.bind_keys([
                gpui::KeyBinding::new("escape", actions::Cancel, context),
                gpui::KeyBinding::new("ctrl-shift-enter", actions::ToggleDialogMaximized, context),
                gpui::KeyBinding::new("ctrl-shift-backspace", actions::ResetDialogSize, context),
            ]);
        });
    }

    /// A JSON array that the dialog pretty-prints to about 3000 lines.
    fn long_json() -> String {
        let items: Vec<String> = (0..1000).map(|id| format!(r#"{{"id":{id}}}"#)).collect();
        format!("[{}]", items.join(","))
    }

    fn open_in_panel(cx: &mut TestAppContext) -> (Entity<CellEditorModal>, &mut VisualTestContext) {
        bind_keys(cx);

        let (host, window) = cx.add_window_view(|window, cx| PanelHost {
            modal: cx.new(|cx| CellEditorModal::new(window, cx)),
        });
        window.simulate_resize(WINDOW);
        let modal = window.update(|_, cx| host.read(cx).modal.clone());

        window.update(|window, cx| {
            modal.update(cx, |modal, cx| {
                modal.open(
                    0,
                    0,
                    long_json(),
                    false,
                    Some(("raw_result".to_string(), "TEXT".to_string())),
                    window,
                    cx,
                );
            });
        });
        window.run_until_parked();

        let lines = window.update(|_, cx| modal.read(cx).text(cx).lines().count());
        assert!(lines >= 3000, "the value spans {lines} lines");

        (modal, window)
    }

    fn bounds_of(frame: &AccessibilityFrame, id: &str) -> Bounds<Pixels> {
        let suffix = format!(".{id}");
        frame
            .nodes()
            .find(|(_, node)| node.id() == id || node.id().ends_with(&suffix))
            .map(|(_, node)| node.bounds())
            .unwrap_or_else(|| panic!("`{id}` is not drawn"))
    }

    fn inside(inner: Bounds<Pixels>, outer: Bounds<Pixels>) -> bool {
        let tolerance = px(0.5);
        inner.origin.x >= outer.origin.x - tolerance
            && inner.origin.y >= outer.origin.y - tolerance
            && inner.origin.x + inner.size.width <= outer.origin.x + outer.size.width + tolerance
            && inner.origin.y + inner.size.height <= outer.origin.y + outer.size.height + tolerance
    }

    /// The card's bounds: centered in the panel at the size the dialog says.
    fn card_bounds(
        modal: &Entity<CellEditorModal>,
        window: &mut VisualTestContext,
    ) -> Bounds<Pixels> {
        let card = window.update(|_, cx| modal.read(cx).card_size(PANEL.size));
        Bounds {
            origin: point(
                PANEL.origin.x + (PANEL.size.width - card.width) / 2.0,
                PANEL.origin.y + (PANEL.size.height - card.height) / 2.0,
            ),
            size: card,
        }
    }

    #[track_caller]
    fn assert_chrome_inside(
        modal: &Entity<CellEditorModal>,
        window: &mut VisualTestContext,
        capture: &FrameCapture,
        state: &str,
    ) {
        let frame = capture.frame(window);
        let card = card_bounds(modal, window);
        assert!(
            inside(card, PANEL),
            "{state}: card {card:?} leaves the panel {PANEL:?}"
        );

        for id in CHROME {
            let bounds = bounds_of(&frame, id);
            assert!(
                inside(bounds, card),
                "{state}: `{id}` at {bounds:?} is outside the card {card:?}"
            );
            assert!(
                inside(bounds, PANEL),
                "{state}: `{id}` at {bounds:?} is outside the panel {PANEL:?}"
            );
        }
    }

    fn corner_of(card: Bounds<Pixels>) -> Point<Pixels> {
        point(
            card.origin.x + card.size.width - px(3.0),
            card.origin.y + card.size.height - px(3.0),
        )
    }

    fn drag(window: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
        window.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        window.run_until_parked();
        window.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        window.run_until_parked();
        window.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        window.run_until_parked();
    }

    fn double_click(window: &mut VisualTestContext, position: Point<Pixels>) {
        for click_count in [1, 2] {
            window.simulate_event(MouseDownEvent {
                position,
                modifiers: Modifiers::default(),
                button: MouseButton::Left,
                click_count,
                first_mouse: false,
            });
            window.simulate_event(MouseUpEvent {
                position,
                modifiers: Modifiers::default(),
                button: MouseButton::Left,
                click_count,
            });
        }
        window.run_until_parked();
    }

    fn is_maximized(modal: &Entity<CellEditorModal>, window: &mut VisualTestContext) -> bool {
        window.update(|_, cx| modal.read(cx).is_maximized())
    }

    #[gpui::test]
    fn the_header_and_footer_stay_in_a_small_panel_at_every_size(cx: &mut TestAppContext) {
        let (modal, window) = open_in_panel(cx);
        let capture = FrameCapture::observe(window);

        assert_chrome_inside(&modal, window, &capture, "default size");
        let card = card_bounds(&modal, window);
        assert!(
            card.size.height < DEFAULT_SIZE.height,
            "the default card is clamped to the panel: {card:?}"
        );

        window.simulate_keystrokes("ctrl-shift-enter");
        window.run_until_parked();
        assert!(is_maximized(&modal, window));
        assert_chrome_inside(&modal, window, &capture, "maximized");

        // Drawn at the panel's share, not the window's: the close button sits
        // in the panel's margin of 3% plus the header padding.
        let close = bounds_of(&capture.frame(window), "modal-close");
        let panel_right = PANEL.origin.x + PANEL.size.width;
        let margin = PANEL.size.width * (1.0 - MAXIMIZED_WINDOW_SHARE) / 2.0;
        let close_right = close.origin.x + close.size.width;
        assert!(
            close_right < panel_right - margin && close_right > panel_right - margin - px(60.0),
            "maximized fills the panel: close button at {close:?}"
        );

        window.simulate_keystrokes("ctrl-shift-enter");
        window.run_until_parked();
        assert!(!is_maximized(&modal, window));

        let card = card_bounds(&modal, window);
        drag(window, corner_of(card), point(px(1590.0), px(990.0)));
        assert_chrome_inside(&modal, window, &capture, "dragged past the panel");

        let card = card_bounds(&modal, window);
        drag(window, corner_of(card), point(px(0.0), px(0.0)));
        assert_chrome_inside(&modal, window, &capture, "dragged small");
    }

    /// The default card in a window large enough for it: unchanged by the
    /// panel clamp, with a 3000-line value.
    #[gpui::test]
    fn the_header_and_footer_stay_with_a_long_value_in_the_window(cx: &mut TestAppContext) {
        bind_keys(cx);
        let (modal, window) = cx.add_window_view(CellEditorModal::new);
        window.simulate_resize(WINDOW);
        window.update(|window, cx| {
            modal.update(cx, |modal, cx| {
                modal.open(0, 0, long_json(), false, None, window, cx);
            });
        });
        window.run_until_parked();
        let capture = FrameCapture::observe(window);

        let whole = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: WINDOW,
        };
        for maximized in [false, true] {
            if maximized {
                window.simulate_keystrokes("ctrl-shift-enter");
                window.run_until_parked();
            }
            let frame = capture.frame(window);
            let card = window.update(|_, cx| modal.read(cx).card_size(WINDOW));
            let card = Bounds {
                origin: point(
                    (WINDOW.width - card.width) / 2.0,
                    (WINDOW.height - card.height) / 2.0,
                ),
                size: card,
            };
            for id in CHROME {
                let bounds = bounds_of(&frame, id);
                assert!(
                    inside(bounds, card) && inside(bounds, whole),
                    "maximized {maximized}: `{id}` at {bounds:?} is outside the card {card:?}"
                );
            }
        }
        assert_eq!(
            window
                .update(|_, cx| modal.read(cx).card_size(WINDOW))
                .height,
            WINDOW.height * MAXIMIZED_WINDOW_SHARE
        );
    }

    #[gpui::test]
    fn a_double_click_on_the_title_toggles_maximized(cx: &mut TestAppContext) {
        let (modal, window) = open_in_panel(cx);
        let capture = FrameCapture::observe(window);

        let title = bounds_of(&capture.frame(window), "modal-title-bar");
        double_click(window, title.center());
        assert!(
            is_maximized(&modal, window),
            "the first double click maximizes"
        );

        let title = bounds_of(&capture.frame(window), "modal-title-bar");
        double_click(window, title.center());
        assert!(!is_maximized(&modal, window), "the second one restores");

        let title = bounds_of(&capture.frame(window), "modal-title-bar");
        window.simulate_click(title.center(), Modifiers::default());
        window.run_until_parked();
        assert!(!is_maximized(&modal, window), "a single click does nothing");
    }

    #[gpui::test]
    fn reset_size_returns_to_the_default_and_forgets_the_stored_size(cx: &mut TestAppContext) {
        let stored = Rc::new(RefCell::new(Vec::<Option<EditorGeometry>>::new()));
        let store = stored.clone();
        cx.update(|cx| {
            install_editor_geometry_store(
                || {
                    Some(EditorGeometry {
                        width: 640.0,
                        height: 400.0,
                        maximized: false,
                    })
                },
                move |geometry| store.borrow_mut().push(geometry),
                cx,
            )
        });

        let (modal, window) = open_in_panel(cx);
        let capture = FrameCapture::observe(window);
        assert_eq!(
            window.update(|_, cx| modal.read(cx).card_size(PANEL.size)),
            size(px(640.0), px(400.0))
        );

        window.simulate_keystrokes("ctrl-shift-backspace");
        window.run_until_parked();

        assert!(window.update(|_, cx| modal.read(cx).has_default_size()));
        assert_eq!(
            stored.borrow().last().copied(),
            Some(None),
            "the store forgets it"
        );
        assert_eq!(window.update(|_, cx| remembered_geometry(cx)), None);
        assert_chrome_inside(&modal, window, &capture, "after the reset");

        // The button does the same from a maximized dialog.
        window.simulate_keystrokes("ctrl-shift-enter");
        window.run_until_parked();
        assert!(is_maximized(&modal, window));
        let reset = bounds_of(&capture.frame(window), "cell-editor-reset-size");
        window.simulate_click(reset.center(), Modifiers::default());
        window.run_until_parked();
        assert!(window.update(|_, cx| modal.read(cx).has_default_size()));
        assert_eq!(window.update(|_, cx| remembered_geometry(cx)), None);
    }

    #[gpui::test]
    fn the_maximize_tooltip_names_the_shortcut(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let label = super::with_shortcut(
                "Maximize",
                dbflux_core::keymap_types::Command::ToggleDialogMaximized,
                super::MAXIMIZE_SHORTCUT_FALLBACK,
                cx,
            );
            assert_eq!(
                label.as_ref(),
                format!("Maximize ({})", super::MAXIMIZE_SHORTCUT_FALLBACK)
            );
        });
    }
}
