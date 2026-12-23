//! Where the query tabs' Run sends its SQL: this machine, or a target the
//! person added and picked (`docs/adr/0001-separate-workspace-resources-from-execution-targets.md`,
//! decisions 3 and 9).
//!
//! The choice sits beside Run and is never made for the person: this
//! machine is the default, a remote target is used only once picked, and
//! the first run on each one asks before any SQL leaves. Only addresses are
//! remembered (`athena://REGION/WORKGROUP`); credentials are found by the
//! target each time it runs. A build with no remote target shows none of
//! this.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::{v_flex, ActiveTheme, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::compute::execution::Place;
use crate::i18n::{tr, trf};

/// The settings the choice is kept in, one address per line.
const KNOWN_KEY: &str = "run_targets";
const CURRENT_KEY: &str = "run_target";
const CONSENTED_KEY: &str = "run_targets_consented";

/// The targets the window knows of and the one Run uses.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RunTargets {
    pub current: Place,
    /// The remote targets added, in the order added.
    pub known: Vec<Place>,
    /// Addresses the person agreed to send SQL to.
    consented: Vec<String>,
}

impl RunTargets {
    /// What the settings remember; this machine when they say nothing a
    /// build can read, as when the target's feature is not in it.
    pub(crate) fn load() -> Self {
        // A test's window starts on this machine, whatever the person
        // running the tests last picked.
        if cfg!(test) {
            return Self::default();
        }
        let read = |key| crate::storage::history::get_setting(key).ok().flatten();
        Self::from_settings(
            read(KNOWN_KEY).as_deref(),
            read(CURRENT_KEY).as_deref(),
            read(CONSENTED_KEY).as_deref(),
        )
    }

    fn from_settings(known: Option<&str>, current: Option<&str>, consented: Option<&str>) -> Self {
        let lines = |text: Option<&str>| -> Vec<String> {
            text.unwrap_or_default()
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect()
        };
        let mut known: Vec<Place> = lines(known)
            .iter()
            .filter_map(|address| Place::parse(address).ok())
            .filter(|place| !place.is_local())
            .collect();
        known.dedup();
        let current = current
            .and_then(|address| Place::parse(address).ok())
            .filter(|place| known.contains(place))
            .unwrap_or_default();
        Self {
            current,
            known,
            consented: lines(consented),
        }
    }

    fn save(&self, cx: &App) {
        let known = self
            .known
            .iter()
            .map(Place::address)
            .collect::<Vec<_>>()
            .join("\n");
        let current = self.current.address();
        let consented = self.consented.join("\n");
        let epoch = crate::storage::epoch::Epoch::now();
        cx.background_executor()
            .spawn(async move {
                epoch.run(|| {
                    let _ = crate::storage::history::set_setting(KNOWN_KEY, &known);
                    let _ = crate::storage::history::set_setting(CURRENT_KEY, &current);
                    let _ = crate::storage::history::set_setting(CONSENTED_KEY, &consented);
                })
            })
            .detach();
    }

    /// Add `place` if it is new, and pick it.
    pub(crate) fn add(&mut self, place: Place, cx: &App) {
        if !place.is_local() && !self.known.contains(&place) {
            self.known.push(place.clone());
        }
        self.current = place;
        self.save(cx);
    }

    pub(crate) fn pick(&mut self, place: Place, cx: &App) {
        self.current = place;
        self.save(cx);
    }

    /// Forget a remote target and the consent given to it; Run goes back
    /// to this machine if it was the one picked.
    pub(crate) fn forget(&mut self, place: &Place, cx: &App) {
        self.known.retain(|known| known != place);
        let address = place.address();
        self.consented.retain(|consented| *consented != address);
        if self.current == *place {
            self.current = Place::Local;
        }
        self.save(cx);
    }

    /// Whether Run may send to the current target without asking first.
    pub(crate) fn may_send(&self) -> bool {
        self.current.is_local() || self.consented.contains(&self.current.address())
    }

    pub(crate) fn consent(&mut self, cx: &App) {
        let address = self.current.address();
        if !self.consented.contains(&address) {
            self.consented.push(address);
        }
        self.save(cx);
    }
}

/// How a target is named on its button and in its menu.
pub(crate) fn label(place: &Place) -> String {
    if place.is_local() {
        return tr("workspace.target.local").to_string();
    }
    let address = place.address();
    match address.split_once("://") {
        Some((scheme, rest)) if !rest.is_empty() => format!("{} · {rest}", engine_name(scheme)),
        Some((scheme, _)) => engine_name(scheme),
        None => address,
    }
}

/// `athena` → `Athena`: how an engine's name reads in the window.
pub(crate) fn engine_name(engine: &str) -> String {
    let mut chars = engine.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// The menu under the target button: each target to pick, then a way to
/// disconnect the remote one picked. Connecting one is the Open menu's.
pub(crate) fn menu_items(
    targets: &RunTargets,
    on_pick: impl Fn(Place, &mut Window, &mut App) + Clone + 'static,
    on_forget: impl Fn(Place, &mut Window, &mut App) + 'static,
) -> Vec<PopupMenuItem> {
    let mut items = Vec::new();
    for place in std::iter::once(Place::Local).chain(targets.known.iter().cloned()) {
        let checked = place == targets.current;
        let on_pick = on_pick.clone();
        items.push(
            PopupMenuItem::new(label(&place))
                .checked(checked)
                .on_click(move |_, window, cx| on_pick(place.clone(), window, cx)),
        );
    }
    if !targets.current.is_local() {
        let place = targets.current.clone();
        items.push(PopupMenuItem::separator());
        items.push(
            PopupMenuItem::new(trf("workspace.target.forget", &[&label(&place)]))
                .on_click(move |_, window, cx| on_forget(place.clone(), window, cx)),
        );
    }
    items
}

/// Ask for a remote target's address; `on_added` gets it once it parses as
/// one.
pub(crate) fn open_add_dialog(
    on_added: impl Fn(Place, &mut Window, &mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("athena://us-east-1/primary"));
    let error: Entity<Option<String>> = cx.new(|_| None);
    window.open_dialog(cx, move |dialog, _, cx| {
        let submit = {
            let (input, error, on_added) = (input.clone(), error.clone(), on_added.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let text = input.read(cx).value().trim().to_string();
                match Place::parse(&text) {
                    Ok(place) if !place.is_local() => {
                        window.close_dialog(cx);
                        on_added(place, window, cx);
                    }
                    Ok(_) => error.update(cx, |error, cx| {
                        *error = Some(tr("workspace.target.add.local").to_string());
                        cx.notify();
                    }),
                    Err(message) => error.update(cx, |error, cx| {
                        *error = Some(message);
                        cx.notify();
                    }),
                }
            }
        };
        let problem = error.read(cx).clone();
        dialog
            .title(tr("workspace.target.add.title"))
            .w(crate::workspace::ui::scale::design(460.))
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("workspace.target.add.description")),
                    )
                    .child(Input::new(&input))
                    .when_some(problem, |this, problem| {
                        this.child(div().text_sm().text_color(cx.theme().danger).child(problem))
                    }),
            )
            .footer(
                DialogFooter::new()
                    .gap_2()
                    .child(
                        Button::new("run-target-add-cancel")
                            .outline()
                            .label(tr("common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("run-target-add")
                            .primary()
                            .label(tr("workspace.target.add.confirm"))
                            .on_click(submit),
                    ),
            )
    });
}

/// The first run on `place`: say what leaves the machine and where, and
/// run only when the person says so.
pub(crate) fn ask_consent(
    place: &Place,
    on_send: impl Fn(&mut Window, &mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let name = label(place);
    window.open_dialog(cx, move |dialog, _, _| {
        let on_send = on_send.clone();
        dialog
            .title(trf("workspace.target.consent.title", &[&name]))
            .w(crate::workspace::ui::scale::design(460.))
            .child(
                div()
                    .text_sm()
                    .child(trf("workspace.target.consent.body", &[&name])),
            )
            .footer(
                DialogFooter::new()
                    .gap_2()
                    .child(
                        Button::new("run-target-consent-cancel")
                            .outline()
                            .label(tr("common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("run-target-consent-send")
                            .primary()
                            .label(tr("workspace.target.consent.send"))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                on_send(window, cx);
                            }),
                    ),
            )
    });
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui_kit's glob brings a `test` of its own.
    use super::{engine_name, label, RunTargets};
    use crate::compute::execution::Place;
    use crate::i18n::tr;

    #[test]
    fn the_settings_give_back_what_was_picked_and_nothing_unreadable() {
        let targets = RunTargets::from_settings(
            Some("mock://\nredshift://x\nlocal\nmock://\n"),
            Some("mock://"),
            Some("mock://"),
        );
        // An address this build cannot read, this machine and a repeat
        // are dropped from the list of remote targets.
        assert_eq!(targets.known, vec![Place::Mock]);
        assert_eq!(targets.current, Place::Mock);
        assert!(targets.may_send());

        // A current target that is not among the known ones is this machine.
        let stray = RunTargets::from_settings(None, Some("mock://"), None);
        assert_eq!(stray.current, Place::Local);
        assert!(stray.may_send());

        // Picked but never agreed to: Run asks first.
        let unasked = RunTargets::from_settings(Some("mock://"), Some("mock://"), None);
        assert!(!unasked.may_send());
    }

    #[test]
    fn a_target_reads_as_its_engine_and_where() {
        assert_eq!(label(&Place::Local), tr("workspace.target.local"));
        assert_eq!(label(&Place::Mock), "Mock");
        assert_eq!(engine_name("athena"), "Athena");
        assert_eq!(engine_name(""), "");
    }
}
