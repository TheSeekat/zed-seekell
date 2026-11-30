//! An edit prediction provider that shows the first entry of the completions
//! menu as ghost text, without opening the menu.
//!
//! It asks the language servers for completions at the cursor, ranks them the
//! same way the completions menu does, and offers the rest of the first entry
//! that continues the word being typed. Accepting the prediction (`tab`)
//! inserts that text.

use std::{
    ops::Range,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use edit_prediction_types::{
    EditPrediction, EditPredictionDelegate, EditPredictionDiscardReason, EditPredictionIconSet,
    EditPredictionRequestTrigger,
};
use editor::{EditorSettings, code_context_menus::CompletionsMenu};
use fuzzy::StringMatchCandidate;
use gpui::{App, Context, Entity, Task, WeakEntity};
use icons::IconName;
use language::{Anchor, Buffer, BufferSnapshot, CharKind, CharScopeContext, EditPreview};
use project::{Completion, Project};
use settings::Settings as _;
use snippet::Snippet;
use text::ToOffset as _;

pub struct LanguageServerEditPredictionDelegate {
    project: WeakEntity<Project>,
    pending_request: Option<Task<()>>,
    current_prediction: Option<CurrentPrediction>,
}

struct CurrentPrediction {
    snapshot: BufferSnapshot,
    edits: Arc<[(Range<Anchor>, Arc<str>)]>,
    edit_preview: EditPreview,
}

impl CurrentPrediction {
    fn interpolate(&self, new_snapshot: &BufferSnapshot) -> Option<Vec<(Range<Anchor>, Arc<str>)>> {
        edit_prediction_types::interpolate_edits(&self.snapshot, new_snapshot, &self.edits)
            .filter(|edits| !edits.is_empty())
    }
}

impl LanguageServerEditPredictionDelegate {
    pub fn new(project: WeakEntity<Project>) -> Self {
        Self {
            project,
            pending_request: None,
            current_prediction: None,
        }
    }
}

impl EditPredictionDelegate for LanguageServerEditPredictionDelegate {
    fn name() -> &'static str {
        "language-server"
    }

    fn display_name() -> &'static str {
        "Language Server"
    }

    /// The completions menu takes precedence: while it is open, the ghost text is hidden.
    fn show_predictions_in_menu() -> bool {
        false
    }

    fn supports_jump_to_edit() -> bool {
        false
    }

    fn icons(&self, _cx: &App) -> EditPredictionIconSet {
        EditPredictionIconSet::new(IconName::Code)
    }

    fn is_enabled(&self, _buffer: &Entity<Buffer>, _cursor_position: Anchor, _cx: &App) -> bool {
        true
    }

    fn is_refreshing(&self, _cx: &App) -> bool {
        self.pending_request.is_some()
    }

    fn refresh(
        &mut self,
        buffer: Entity<Buffer>,
        cursor_position: Anchor,
        debounce_duration: Duration,
        _trigger: EditPredictionRequestTrigger,
        cx: &mut Context<Self>,
    ) {
        let snapshot = buffer.read(cx).snapshot();
        let cursor_offset = cursor_position.to_offset(&snapshot);
        let Some(query) = completion_query(&snapshot, cursor_offset) else {
            self.pending_request = None;
            self.current_prediction = None;
            return;
        };
        let project = self.project.clone();
        let snippet_sort_order = EditorSettings::get_global(cx).snippet_sort_order;

        self.pending_request = Some(cx.spawn(async move |this, cx| {
            if !debounce_duration.is_zero() {
                cx.background_executor().timer(debounce_duration).await;
            }

            let Some(project) = project.upgrade() else {
                return;
            };
            let completions_task = project.update(cx, |project, cx| {
                project.completions(
                    &buffer,
                    cursor_position,
                    lsp::CompletionContext {
                        trigger_kind: lsp::CompletionTriggerKind::INVOKED,
                        trigger_character: None,
                    },
                    cx,
                )
            });
            let completions = match completions_task.await {
                Ok(responses) => responses
                    .into_iter()
                    .flat_map(|response| response.completions)
                    .collect::<Vec<_>>(),
                Err(error) => {
                    log::debug!("language server edit prediction: completions failed: {error:#}");
                    Vec::new()
                }
            };

            let ghost_text = first_ghost_text(
                &completions,
                &query,
                &snapshot,
                cursor_offset,
                snippet_sort_order,
                cx.background_executor().clone(),
            )
            .await;

            let new_prediction = match ghost_text {
                Some(ghost_text) => {
                    // The editor passes a left-biased cursor anchor, which would draw the ghost
                    // text before the cursor. Anchor it after the cursor instead, the same way
                    // `interpolate_edits` does once the user keeps typing.
                    let insertion = snapshot.anchor_after(cursor_offset);
                    let edits: Arc<[(Range<Anchor>, Arc<str>)]> =
                        vec![(insertion..insertion, ghost_text.into())].into();
                    let edit_preview = buffer
                        .read_with(cx, |buffer, cx| buffer.preview_edits(edits.clone(), cx))
                        .await;
                    Some(CurrentPrediction {
                        snapshot,
                        edits,
                        edit_preview,
                    })
                }
                None => None,
            };

            if let Err(error) = this.update(cx, |this, cx| {
                this.current_prediction = new_prediction;
                this.pending_request = None;
                cx.notify();
            }) {
                log::debug!("language server edit prediction: delegate dropped: {error:#}");
            }
        }));
    }

    fn accept(&mut self, _cx: &mut Context<Self>) {
        self.pending_request = None;
        self.current_prediction = None;
    }

    fn discard(&mut self, _reason: EditPredictionDiscardReason, _cx: &mut Context<Self>) {
        self.pending_request = None;
        self.current_prediction = None;
    }

    fn suggest(
        &mut self,
        buffer: &Entity<Buffer>,
        _cursor_position: Anchor,
        cx: &mut Context<Self>,
    ) -> Option<EditPrediction> {
        let current_prediction = self.current_prediction.as_ref()?;
        let edits = current_prediction.interpolate(&buffer.read(cx).snapshot())?;
        Some(EditPrediction::Local {
            id: None,
            edits,
            cursor_position: None,
            edit_preview: Some(current_prediction.edit_preview.clone()),
        })
    }
}

/// The word being typed before the cursor, the same query the completions menu
/// filters with. `None` when the cursor is not at the end of a word, so no
/// ghost text appears after whitespace or punctuation, or in the middle of a word.
fn completion_query(snapshot: &BufferSnapshot, cursor_offset: usize) -> Option<String> {
    let (word_range, kind) =
        snapshot.surrounding_word(cursor_offset, Some(CharScopeContext::Completion));
    if kind != Some(CharKind::Word) || cursor_offset <= word_range.start {
        return None;
    }
    if word_range.end > cursor_offset {
        return None;
    }
    Some(
        snapshot
            .text_for_range(word_range.start..cursor_offset)
            .collect(),
    )
}

/// Ranks the completions like the completions menu does and returns the ghost
/// text of the first one that continues what was typed.
async fn first_ghost_text(
    completions: &[Completion],
    query: &str,
    snapshot: &BufferSnapshot,
    cursor_offset: usize,
    snippet_sort_order: settings::SnippetSortOrder,
    executor: gpui::BackgroundExecutor,
) -> Option<String> {
    if completions.is_empty() {
        return None;
    }
    let candidates = completions
        .iter()
        .enumerate()
        .map(|(index, completion)| StringMatchCandidate::new(index, completion.filter_text()))
        .collect::<Vec<_>>();
    let smart_case = query.chars().any(|character| character.is_uppercase());
    let matches = fuzzy::match_strings(
        &candidates,
        query,
        smart_case,
        false,
        1000,
        &AtomicBool::new(false),
        executor,
    )
    .await;
    let matches =
        CompletionsMenu::sort_string_matches(matches, Some(query), snippet_sort_order, completions);

    matches.iter().find_map(|string_match| {
        let completion = completions.get(string_match.candidate_id)?;
        let replace_start = completion.replace_range.start.to_offset(snapshot);
        if replace_start > cursor_offset {
            return None;
        }
        let typed = snapshot
            .text_for_range(replace_start..cursor_offset)
            .collect::<String>();
        ghost_text_for_completion(&completion.new_text, completion.is_snippet(), &typed)
    })
}

/// The text to show after the cursor for a completion, given what was already
/// typed in the completion's range. For snippets, the text stops at the first
/// tab stop, so accepting leaves the cursor where the snippet expects input.
fn ghost_text_for_completion(new_text: &str, is_snippet: bool, typed: &str) -> Option<String> {
    let text = if is_snippet {
        let snippet = Snippet::parse(new_text).ok()?;
        let first_tab_stop = snippet
            .tabstops
            .iter()
            .flat_map(|tab_stop| tab_stop.ranges.iter())
            .map(|range| range.start)
            .min()
            .and_then(|start| usize::try_from(start).ok())
            .unwrap_or(snippet.text.len());
        snippet.text.get(..first_tab_stop)?.to_string()
    } else {
        new_text.to_string()
    };
    let rest = text.strip_prefix(typed)?;
    if rest.is_empty() {
        None
    } else {
        Some(rest.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor::{
        EditPredictionRequestTrigger as Trigger, actions::AcceptEditPrediction,
        test::editor_lsp_test_context::EditorLspTestContext,
    };
    use gpui::{AppContext as _, TestAppContext, UpdateGlobal as _};
    use settings::SettingsStore;

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
        });
    }

    async fn lsp_context(cx: &mut TestAppContext) -> EditorLspTestContext {
        init_test(cx);
        let mut cx = EditorLspTestContext::new_rust(
            lsp::ServerCapabilities {
                completion_provider: Some(lsp::CompletionOptions::default()),
                ..lsp::ServerCapabilities::default()
            },
            cx,
        )
        .await;
        cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings
                        .project
                        .all_languages
                        .defaults
                        .show_completions_on_input = Some(false);
                });
            });
        });
        let project = cx
            .update_editor(|editor, _, _| editor.project().cloned())
            .expect("test editor has a project");
        let provider = cx.new(|_| LanguageServerEditPredictionDelegate::new(project.downgrade()));
        cx.update_editor(|editor, window, cx| {
            editor.set_edit_prediction_provider(Some(provider), Trigger::EditorCreated, window, cx);
        });
        cx
    }

    fn completion_item(label: &str) -> lsp::CompletionItem {
        lsp::CompletionItem {
            label: label.to_string(),
            ..lsp::CompletionItem::default()
        }
    }

    #[gpui::test]
    async fn test_first_completion_is_shown_as_ghost_text(cx: &mut TestAppContext) {
        let mut cx = lsp_context(cx).await;
        let _requests =
            cx.set_request_handler::<lsp::request::Completion, _, _>(|_, _, _| async move {
                Ok(Some(lsp::CompletionResponse::Array(vec![
                    completion_item("format"),
                    completion_item("println"),
                    completion_item("print"),
                ])))
            });

        cx.set_state("fn main() { ˇ }");
        cx.simulate_keystrokes("p r i");
        cx.run_until_parked();

        cx.update_editor(|editor, _, _| {
            assert!(
                editor.has_active_edit_prediction(),
                "the first completion should be shown as ghost text"
            );
            assert!(
                !editor.context_menu_visible(),
                "the completions menu should stay closed"
            );
        });

        cx.update_editor(|editor, window, cx| {
            editor.accept_edit_prediction(&AcceptEditPrediction, window, cx)
        });
        cx.assert_editor_state("fn main() { printˇ }");
    }

    #[gpui::test]
    async fn test_no_ghost_text_after_whitespace(cx: &mut TestAppContext) {
        let mut cx = lsp_context(cx).await;
        let _requests =
            cx.set_request_handler::<lsp::request::Completion, _, _>(|_, _, _| async move {
                Ok(Some(lsp::CompletionResponse::Array(vec![completion_item(
                    "print",
                )])))
            });

        cx.set_state("fn main() { priˇ }");
        cx.simulate_keystrokes("space");
        cx.run_until_parked();

        cx.update_editor(|editor, _, _| {
            assert!(!editor.has_active_edit_prediction());
        });
    }

    #[test]
    fn test_plain_completion_shows_the_rest_of_the_word() {
        assert_eq!(
            ghost_text_for_completion("println", false, "pri"),
            Some("ntln".to_string())
        );
    }

    #[test]
    fn test_completion_that_does_not_continue_the_word_is_skipped() {
        assert_eq!(ghost_text_for_completion("Println", false, "pri"), None);
        assert_eq!(ghost_text_for_completion("format", false, "pri"), None);
    }

    #[test]
    fn test_completion_equal_to_typed_text_is_skipped() {
        assert_eq!(ghost_text_for_completion("print", false, "print"), None);
    }

    #[test]
    fn test_snippet_stops_at_first_tab_stop() {
        assert_eq!(
            ghost_text_for_completion("push(${1:value})", true, "pu"),
            Some("sh(".to_string())
        );
        assert_eq!(
            ghost_text_for_completion("len()$0", true, "le"),
            Some("n()".to_string())
        );
        assert_eq!(
            ghost_text_for_completion("is_empty()", true, "is_"),
            Some("empty()".to_string())
        );
    }

    #[gpui::test]
    async fn test_ghost_text_is_drawn_after_the_cursor(cx: &mut TestAppContext) {
        let mut cx = lsp_context(cx).await;
        let _requests =
            cx.set_request_handler::<lsp::request::Completion, _, _>(|_, params, _| async move {
                let position = params.text_document_position.position;
                let word_start = lsp::Position::new(position.line, 12);
                let item = |label: &str| lsp::CompletionItem {
                    label: label.to_string(),
                    text_edit: Some(lsp::CompletionTextEdit::Edit(lsp::TextEdit {
                        range: lsp::Range::new(word_start, position),
                        new_text: label.to_string(),
                    })),
                    ..lsp::CompletionItem::default()
                };
                Ok(Some(lsp::CompletionResponse::Array(vec![
                    item("print"),
                    item("println"),
                    item("prices"),
                    item("format"),
                ])))
            });

        cx.set_state("fn main() { ˇ }");
        let line_start = "fn main() { ";
        let mut typed = String::new();
        for (key, expected_line) in [
            ("p", "fn main() { prices }"),
            ("r", "fn main() { prices }"),
            ("i", "fn main() { prices }"),
            ("n", "fn main() { print }"),
            ("t", "fn main() { println }"),
            ("l", "fn main() { println }"),
        ] {
            cx.simulate_keystrokes(key);
            typed.push_str(key);
            cx.run_until_parked();
            let (display_text, cursor_column) = cx.update_editor(|editor, window, cx| {
                let snapshot = editor.snapshot(window, cx);
                let cursor_column = editor
                    .selections
                    .newest_display(&snapshot.display_snapshot)
                    .head()
                    .column();
                (editor.display_text(cx), cursor_column)
            });
            assert_eq!(display_text, expected_line, "after typing {typed:?}");
            assert_eq!(
                cursor_column as usize,
                line_start.len() + typed.len(),
                "the cursor should sit right after {typed:?}, before the ghost text"
            );
        }
    }
}
