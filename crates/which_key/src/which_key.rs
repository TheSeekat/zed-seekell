//! Which-key support for Zed.

mod pending_bindings;
mod pending_keystrokes_indicator;
mod which_key_modal;
mod which_key_settings;

use gpui::{
    Action, App, AppContext as _, DismissEvent, KeybindingKeystroke, Keystroke,
    PlatformKeyboardMapper, SharedString, Window,
};
pub use pending_keystrokes_indicator::PendingKeystrokesIndicator;
use settings::KeybindSource;
use settings::Settings;
use std::{sync::LazyLock, time::Duration};
use util::ResultExt;
use which_key_modal::WhichKeyModal;
use which_key_settings::WhichKeySettings;
use workspace::MultiWorkspace;

gpui::actions!(
    which_key,
    [
        /// Shows the bindings that can complete the pending key sequence. Must be bound to a
        /// single keystroke.
        ShowPendingBindings
    ]
);

pub(crate) struct PendingBinding {
    pub(crate) remaining_keystrokes: Vec<KeybindingKeystroke>,
    pub(crate) action_name: SharedString,
}

pub(crate) fn map_pending_keystrokes(
    keystrokes: &[Keystroke],
    keyboard_mapper: &dyn PlatformKeyboardMapper,
) -> Vec<KeybindingKeystroke> {
    keystrokes
        .iter()
        .cloned()
        .map(|keystroke| KeybindingKeystroke::new_with_mapper(keystroke, false, keyboard_mapper))
        .collect()
}

pub(crate) fn bindings_for_pending_input(
    window: &Window,
    pending_keystrokes: &[Keystroke],
) -> Vec<PendingBinding> {
    collect_bindings_for_pending_input(window, pending_keystrokes, |_| true)
}

pub(crate) fn bindings_for_which_key(
    window: &Window,
    pending_keystrokes: &[Keystroke],
) -> Vec<PendingBinding> {
    collect_bindings_for_pending_input(window, pending_keystrokes, |binding| {
        let binding_keystrokes = binding.keystrokes();
        !FILTERED_KEYSTROKES.iter().any(|filtered| {
            binding_keystrokes.len() >= filtered.len()
                && binding_keystrokes[..filtered.len()]
                    .iter()
                    .map(|keystroke| keystroke.inner())
                    .eq(filtered.iter())
        })
    })
}

/// The focused seekell menu, as a header label ("goto menu"), if there is one.
///
/// Seekell (the `seekell_mode` setting) has menus opened with a prefix key, where the next
/// keys run commands. Nothing is pending then, so the chord popup doesn't show. The focused
/// editor's key context names the open menu in `seekell_menu` (for example `goto`).
pub(crate) fn seekell_menu_label(window: &Window) -> Option<SharedString> {
    let context_stack = window.context_stack();
    let menu = context_stack
        .iter()
        .rev()
        .find_map(|context| context.get("seekell_menu"))?;
    Some(format!("{menu} menu").into())
}

/// The keys that run a command in the focused seekell menu: seekell's own bindings and the
/// user's. Seekell swallows every other key in a menu, so Zed's defaults are left out.
pub(crate) fn bindings_for_seekell_menu(window: &Window) -> Vec<PendingBinding> {
    collect_bindings_for_pending_input(window, &[], |binding| {
        binding.meta().is_some_and(|meta| {
            matches!(
                KeybindSource::from_meta(meta),
                KeybindSource::Vim | KeybindSource::User
            )
        })
    })
}

/// Opens the which-key popup once a seekell menu has been active for `delay_ms`, and closes
/// it when the menu ends. Runs once the frame after each keystroke has been drawn, when
/// the focused key context shows the new mode.
fn update_seekell_menu_popup(window: &mut Window, cx: &mut App) {
    let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() else {
        return;
    };
    let in_menu = seekell_menu_label(window).is_some();
    let has_pending_input = window.pending_input_keystrokes().is_some();
    multi_workspace.update(cx, |multi_workspace, cx| {
        if !in_menu {
            // A popup for a pending chord is closed by the pending input observer instead.
            if !has_pending_input && multi_workspace.pending_bindings_popup().is_some() {
                multi_workspace.set_pending_bindings_popup(None, cx);
            }
            return;
        }

        let which_key_settings = WhichKeySettings::get_global(cx);
        if !which_key_settings.enabled || multi_workspace.pending_bindings_popup().is_some() {
            return;
        }
        let delay_ms = which_key_settings.delay_ms;
        cx.spawn_in(window, async move |multi_workspace, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay_ms))
                .await;
            multi_workspace
                .update_in(cx, |multi_workspace, window, cx| {
                    let Some(menu_label) = seekell_menu_label(window) else {
                        return;
                    };
                    if multi_workspace.pending_bindings_popup().is_some() {
                        return;
                    }
                    let workspace = multi_workspace.workspace().downgrade();
                    let popup = cx.new(|cx| {
                        WhichKeyModal::new_for_seekell_menu(workspace, menu_label, window, cx)
                    });
                    cx.subscribe(&popup, |multi_workspace, _, _: &DismissEvent, cx| {
                        multi_workspace.set_pending_bindings_popup(None, cx);
                    })
                    .detach();
                    multi_workspace.set_pending_bindings_popup(Some(popup.into()), cx);
                })
                .log_err();
        })
        .detach();
    });
}

fn collect_bindings_for_pending_input(
    window: &Window,
    pending_keystrokes: &[Keystroke],
    mut include_binding: impl FnMut(&gpui::KeyBinding) -> bool,
) -> Vec<PendingBinding> {
    // Which-key uses GPUI's candidate list as is, on purpose, instead of repeating dispatch rules.
    // The list can include a longer chord that can't be typed because a shorter binding for its
    // prefix comes later in the keymap. GPUI's shortcut display shows those chords too.
    window
        .possible_bindings_for_input(pending_keystrokes)
        .into_iter()
        .filter(|binding| include_binding(binding))
        .filter_map(|binding| {
            let remaining_keystrokes = binding.keystrokes().get(pending_keystrokes.len()..)?;
            if remaining_keystrokes.is_empty() {
                return None;
            }
            let remaining_keystrokes = remaining_keystrokes.to_vec();
            let action_name = binding_label(binding.action());
            Some(PendingBinding {
                remaining_keystrokes,
                action_name,
            })
        })
        .collect()
}

fn binding_label(action: &dyn Action) -> SharedString {
    match action.as_any().downcast_ref::<zed_actions::Spawn>() {
        Some(zed_actions::Spawn::ByName { task_name, .. }) => task_name.clone().into(),
        _ => command_palette::humanize_action_name(action.name()).into(),
    }
}

pub fn init(cx: &mut App) {
    WhichKeySettings::register(cx);

    cx.intercept_keystrokes(|_, window, _| {
        // Next-frame callbacks run before that frame is drawn, so wait one more frame: by
        // then the frame drawn after the keystroke has the focused element's new key context.
        window.on_next_frame(|window, _| window.on_next_frame(update_seekell_menu_popup));
    })
    .detach();

    cx.observe_new(|_: &mut MultiWorkspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let mut timer = None;
        cx.observe_pending_input(window, move |multi_workspace, window, cx| {
            if window.pending_input_keystrokes().is_none() {
                // A seekell menu popup stays until the menu ends.
                if seekell_menu_label(window).is_none() {
                    multi_workspace.set_pending_bindings_popup(None, cx);
                }
                timer.take();
                return;
            }

            let which_key_settings = WhichKeySettings::get_global(cx);
            if !which_key_settings.enabled {
                return;
            }

            let delay_ms = which_key_settings.delay_ms;

            timer.replace(cx.spawn_in(window, async move |multi_workspace, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
                multi_workspace
                    .update_in(cx, |multi_workspace, window, cx| {
                        if multi_workspace.pending_bindings_popup().is_some() {
                            return;
                        }

                        let workspace = multi_workspace.workspace().downgrade();
                        let popup = cx.new(|cx| WhichKeyModal::new(workspace, window, cx));
                        cx.subscribe(&popup, |multi_workspace, _, _: &DismissEvent, cx| {
                            multi_workspace.set_pending_bindings_popup(None, cx);
                        })
                        .detach();
                        multi_workspace.set_pending_bindings_popup(Some(popup.into()), cx);
                    })
                    .log_err();
            }));
        })
        .detach();
    })
    .detach();
}

// Hard-coded list of keystrokes to filter out from which-key display
pub static FILTERED_KEYSTROKES: LazyLock<Vec<Vec<Keystroke>>> = LazyLock::new(|| {
    [
        // Modifiers on normal vim commands
        "g j",
        "g k",
        // Duplicate keys with "ctrl" held, e.g. "ctrl-w ctrl-a" is duplicate of "ctrl-w a"
        "ctrl-w ctrl-a",
        "ctrl-w ctrl-c",
        "ctrl-w ctrl-h",
        "ctrl-w ctrl-j",
        "ctrl-w ctrl-k",
        "ctrl-w ctrl-l",
        "ctrl-w ctrl-n",
        "ctrl-w ctrl-o",
        "ctrl-w ctrl-p",
        "ctrl-w ctrl-q",
        "ctrl-w ctrl-s",
        "ctrl-w ctrl-v",
        "ctrl-w ctrl-w",
        "ctrl-w ctrl-]",
        "ctrl-w ctrl-shift-w",
        "ctrl-w ctrl-g t",
        "ctrl-w ctrl-g shift-t",
    ]
    .iter()
    .filter_map(|s| {
        let keystrokes: Result<Vec<_>, _> = s
            .split(' ')
            .map(|keystroke_str| Keystroke::parse(keystroke_str))
            .collect();
        keystrokes.ok()
    })
    .collect()
});

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use collections::HashMap;
    use gpui::{
        BorrowAppContext, Context, Entity, EventEmitter, FocusHandle, Focusable,
        InteractiveElement, IntoElement, KeyBinding, PlatformKeyboardMapper, Render,
        TestAppContext, VisualTestContext, actions, div,
    };
    use workspace::{AppState, ModalView};

    use super::*;

    struct TestKeyboardMapper {
        call_count: Cell<usize>,
    }

    impl PlatformKeyboardMapper for TestKeyboardMapper {
        fn map_key_equivalent(
            &self,
            keystroke: Keystroke,
            use_key_equivalents: bool,
        ) -> KeybindingKeystroke {
            assert!(!use_key_equivalents);
            self.call_count.set(self.call_count.get() + 1);

            #[cfg(target_os = "windows")]
            {
                KeybindingKeystroke::new(
                    keystroke,
                    gpui::Modifiers::control_shift(),
                    "2".to_owned(),
                )
            }
            #[cfg(not(target_os = "windows"))]
            {
                KeybindingKeystroke::from_keystroke(keystroke)
            }
        }

        fn get_key_equivalents(&self) -> Option<&HashMap<char, char>> {
            None
        }
    }

    #[gpui::test]
    fn test_map_pending_keystrokes_uses_platform_mapper(cx: &mut App) {
        let keyboard_mapper = TestKeyboardMapper {
            call_count: Cell::new(0),
        };
        let keystroke = Keystroke::parse("ctrl-@").expect("valid test keystroke");

        let mapped = map_pending_keystrokes(std::slice::from_ref(&keystroke), &keyboard_mapper);

        assert_eq!(keyboard_mapper.call_count.get(), 1);
        let Some(mapped_keystroke) = mapped.first() else {
            panic!("expected mapped pending keystroke");
        };
        assert_eq!(mapped_keystroke.inner(), &keystroke);
        #[cfg(target_os = "windows")]
        {
            assert_eq!(
                mapped_keystroke.modifiers(),
                &gpui::Modifiers::control_shift()
            );
            assert_eq!(mapped_keystroke.key(), "2");
        }

        let expected_display_text = if cfg!(target_os = "windows") {
            "Ctrl-Shift-2"
        } else if cfg!(any(target_os = "linux", target_os = "freebsd")) {
            "Ctrl-@"
        } else {
            "Control-@"
        };
        assert_eq!(
            ui::text_for_keybinding_keystrokes(&mapped, cx),
            expected_display_text
        );
    }

    #[test]
    fn test_binding_label_uses_task_name_for_spawn_by_name() {
        let action = zed_actions::Spawn::ByName {
            task_name: "lazygit".to_string(),
            reveal_target: None,
        };

        assert_eq!(binding_label(&action), "lazygit");
    }

    actions!(which_key_test, [TestChordAction]);

    struct TestModal {
        focus_handle: FocusHandle,
        chord_action_count: usize,
    }

    impl TestModal {
        fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
            Self {
                focus_handle: cx.focus_handle(),
                chord_action_count: 0,
            }
        }
    }

    impl EventEmitter<DismissEvent> for TestModal {}

    impl Focusable for TestModal {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl ModalView for TestModal {}

    impl Render for TestModal {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().track_focus(&self.focus_handle).on_action(cx.listener(
                |this, _: &TestChordAction, _, _| {
                    this.chord_action_count += 1;
                },
            ))
        }
    }

    async fn init_workspace_test(
        cx: &mut TestAppContext,
    ) -> (Entity<MultiWorkspace>, &mut VisualTestContext) {
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            workspace::init(app_state.clone(), cx);
            init(cx);
            cx.update_global::<settings::SettingsStore, _>(|store, cx| {
                store
                    .set_user_settings(r#"{ "which_key": { "enabled": true, "delay_ms": 0 } }"#, cx)
                    .expect("valid test settings");
            });
            cx.bind_keys([KeyBinding::new("ctrl-k ctrl-x", TestChordAction, None)]);
            app_state
        });
        let project = project::Project::test(app_state.fs.clone(), [], cx).await;
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx))
    }

    #[gpui::test]
    async fn test_which_key_shows_for_pending_chord(cx: &mut TestAppContext) {
        let (multi_workspace, cx) = init_workspace_test(cx).await;

        cx.simulate_keystrokes("ctrl-k");
        cx.run_until_parked();
        multi_workspace.read_with(cx, |multi_workspace, _| {
            assert!(multi_workspace.pending_bindings_popup().is_some());
        });

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        multi_workspace.read_with(cx, |multi_workspace, _| {
            assert!(multi_workspace.pending_bindings_popup().is_none());
        });
    }

    #[gpui::test]
    async fn test_which_key_shows_above_open_modal(cx: &mut TestAppContext) {
        let (multi_workspace, cx) = init_workspace_test(cx).await;
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.toggle_modal(window, cx, TestModal::new);
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("ctrl-k");
        cx.run_until_parked();

        assert!(
            workspace.read_with(cx, |workspace, cx| workspace
                .active_modal::<TestModal>(cx)
                .is_some()),
            "which-key should not dismiss the open modal"
        );
        multi_workspace.read_with(cx, |multi_workspace, _| {
            assert!(multi_workspace.pending_bindings_popup().is_some());
        });

        cx.simulate_keystrokes("ctrl-x");
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            let modal = workspace
                .active_modal::<TestModal>(cx)
                .expect("modal should still be open");
            assert_eq!(modal.read(cx).chord_action_count, 1);
        });
        multi_workspace.read_with(cx, |multi_workspace, _| {
            assert!(multi_workspace.pending_bindings_popup().is_none());
        });
    }

    #[gpui::test]
    async fn test_keystroke_without_pending_chord_does_not_notify(cx: &mut TestAppContext) {
        let (multi_workspace, cx) = init_workspace_test(cx).await;
        let notify_count = std::rc::Rc::new(Cell::new(0));
        let _subscription = cx.update(|_, cx| {
            let notify_count = notify_count.clone();
            cx.observe(&multi_workspace, move |_, _| {
                notify_count.set(notify_count.get() + 1);
            })
        });

        cx.simulate_keystrokes("a");
        cx.run_until_parked();

        assert_eq!(notify_count.get(), 0);
    }

    actions!(
        which_key_test,
        [OpenTestMenu, TestMenuCommand, TestDefaultCommand]
    );

    /// Stands in for a seekell editor: `ctrl-g` opens a menu, `s` runs its command.
    struct TestMenuView {
        focus_handle: FocusHandle,
        in_menu: bool,
    }

    impl EventEmitter<DismissEvent> for TestMenuView {}

    impl Focusable for TestMenuView {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl ModalView for TestMenuView {}

    impl Render for TestMenuView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let mut key_context = gpui::KeyContext::default();
            key_context.add("TestMenuView");
            if self.in_menu {
                key_context.set("seekell_menu", "goto");
            }
            div()
                .key_context(key_context)
                .track_focus(&self.focus_handle)
                .on_action(cx.listener(|this, _: &OpenTestMenu, _, cx| {
                    this.in_menu = true;
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &TestMenuCommand, _, cx| {
                    this.in_menu = false;
                    cx.notify();
                }))
        }
    }

    /// Next-frame callbacks only run when a frame is drawn, which tests do by hand. The popup
    /// update waits two frames.
    fn simulate_frames(cx: &mut VisualTestContext) {
        for _ in 0..3 {
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    async fn test_which_key_shows_for_seekell_menu(cx: &mut TestAppContext) {
        let (multi_workspace, cx) = init_workspace_test(cx).await;
        cx.update(|_, cx| {
            let vim = KeybindSource::Vim.meta();
            cx.bind_keys([
                KeyBinding::new(
                    "ctrl-g",
                    OpenTestMenu,
                    Some("TestMenuView && !seekell_menu"),
                )
                .with_meta(vim),
                KeyBinding::new("s", TestMenuCommand, Some("seekell_menu == goto")).with_meta(vim),
                // A Zed default binding: seekell swallows it in a menu, so it isn't listed.
                KeyBinding::new("x", TestDefaultCommand, Some("seekell_menu == goto"))
                    .with_meta(KeybindSource::Default.meta()),
            ]);
        });
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.toggle_modal(window, cx, |_, cx| TestMenuView {
                focus_handle: cx.focus_handle(),
                in_menu: false,
            });
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("ctrl-g");
        simulate_frames(cx);
        cx.update(|window, _| {
            assert_eq!(seekell_menu_label(window), Some("goto menu".into()));
        });
        multi_workspace.read_with(cx, |multi_workspace, _| {
            assert!(multi_workspace.pending_bindings_popup().is_some());
        });
        cx.update(|window, _| {
            let names = bindings_for_seekell_menu(window)
                .into_iter()
                .map(|binding| binding.action_name.to_string())
                .collect::<Vec<_>>();
            assert_eq!(names, ["which key test: test menu command"]);
        });

        cx.simulate_keystrokes("s");
        simulate_frames(cx);
        multi_workspace.read_with(cx, |multi_workspace, _| {
            assert!(multi_workspace.pending_bindings_popup().is_none());
        });
    }
}
