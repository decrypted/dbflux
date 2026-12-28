use super::TasksPanel;
use crate::app::AppStateChanged;
use crate::ui::icons::AppIcon;
use dbflux_components::controls::Button;
use gpui::*;
use uuid::Uuid;

impl TasksPanel {
    /// The connection "Clear queue" acts on from the keyboard: the selected
    /// task's, when queries wait there, else the first connection with a
    /// queue.
    pub fn queue_to_clear(&self, cx: &App) -> Option<Uuid> {
        let state = self.app_state.read(cx);
        let selected = self
            .selected_task(cx)
            .and_then(|task| task.profile_id)
            .filter(|profile_id| state.queued_query_count(*profile_id) > 0);

        selected.or_else(|| {
            state
                .work_gate()
                .queued_query_lanes()
                .first()
                .map(|(profile_id, _)| *profile_id)
        })
    }

    /// Cancels every query waiting on the connection [`Self::queue_to_clear`]
    /// picks. Returns `false` when nothing waits anywhere.
    pub fn clear_selected_queue(&mut self, cx: &mut Context<Self>) -> bool {
        match self.queue_to_clear(cx) {
            Some(profile_id) => {
                self.clear_queue(profile_id, cx);
                true
            }
            None => false,
        }
    }

    /// Cancels every query waiting on `profile_id`'s connection; running
    /// ones keep running.
    pub fn clear_queue(&mut self, profile_id: Uuid, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            state.clear_query_queue(profile_id);
            cx.emit(AppStateChanged);
        });
    }

    /// One "Clear queue (N)" per connection with waiting queries, named after
    /// the connection when more than one has a queue; a single disabled one
    /// while nothing waits.
    pub(super) fn clear_queue_buttons(
        queues: Vec<(Uuid, String, usize)>,
        cx: &mut Context<Self>,
    ) -> Vec<Button> {
        if queues.is_empty() {
            return vec![
                Button::new(
                    "tasks-clear-queue",
                    dbflux_i18n::t!("tasks_panel.clear_queue", count = 0),
                )
                .icon(AppIcon::Clock)
                .disabled(true),
            ];
        }

        let named = queues.len() > 1;
        queues
            .into_iter()
            .map(|(profile_id, connection, count)| {
                let label = if named {
                    dbflux_i18n::t!(
                        "tasks_panel.clear_queue_on",
                        connection = connection,
                        count = count
                    )
                } else {
                    dbflux_i18n::t!("tasks_panel.clear_queue", count = count)
                };

                Button::new(
                    SharedString::from(format!("tasks-clear-queue-{profile_id}")),
                    label,
                )
                .icon(AppIcon::Clock)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.clear_queue(profile_id, cx);
                }))
            })
            .collect()
    }
}
