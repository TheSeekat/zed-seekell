use text::SelectionGoal;
use ui::{Context, Window};

use crate::{Vim, seekell::object::cursor_range, object::Object};

impl Vim {
    /// Selects the object each cursor is over.
    /// Follows seekell convention.
    pub fn select_current_object_seekell(
        &mut self,
        object: Object,
        around: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_recording(cx);
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(Default::default(), window, cx, |s| {
                s.move_with(&mut |map, selection| {
                    let Some(range) = object.seekell_range(map, *selection, around).unwrap_or({
                        let vim_range = object.range(map, *selection, around, None);
                        vim_range.filter(|r| r.start <= cursor_range(selection, map).start)
                    }) else {
                        return;
                    };

                    selection.set_head_tail(range.end, range.start, SelectionGoal::None);
                });
            });
        });
    }

    /// Selects the next object from each cursor which the cursor is not over.
    /// Follows seekell convention.
    pub fn select_next_object_seekell(
        &mut self,
        object: Object,
        around: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_recording(cx);
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(Default::default(), window, cx, |s| {
                s.move_with(&mut |map, selection| {
                    let Ok(Some(range)) = object.seekell_next_range(map, *selection, around) else {
                        return;
                    };

                    selection.set_head_tail(range.end, range.start, SelectionGoal::None);
                });
            });
        });
    }

    /// Selects the previous object from each cursor which the cursor is not over.
    /// Follows seekell convention.
    pub fn select_previous_object_seekell(
        &mut self,
        object: Object,
        around: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_recording(cx);
        self.update_editor(cx, |_, editor, cx| {
            editor.change_selections(Default::default(), window, cx, |s| {
                s.move_with(&mut |map, selection| {
                    let Ok(Some(range)) = object.seekell_previous_range(map, *selection, around)
                    else {
                        return;
                    };

                    selection.set_head_tail(range.start, range.end, SelectionGoal::None);
                });
            });
        });
    }
}
