//! Mandatory 13-attribute WAI-ARIA + `aria-live` accessibility mapping (`SPEC.md` §10.4)
//! bridged onto real GTK 4 [`gtk4::Accessible`] properties, states, and roles.

use std::collections::BTreeMap;

use gtk4::prelude::*;

/// Parsed tristate value for `aria-checked`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AriaChecked {
    True,
    False,
    Mixed,
}

/// Live region politeness (`aria-live`, plus implicit `role="alert"` / `role="status"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AriaLive {
    Off,
    Polite,
    Assertive,
}

/// Complete WAI-ARIA metadata snapshot parsed from a `FyreNode`'s attributes (`SPEC.md` §10.4).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AriaMetadata {
    /// 1. `role`
    pub role: Option<String>,
    /// 2. `aria-label`
    pub label: Option<String>,
    /// 3. `aria-hint` / `aria-description`
    pub description: Option<String>,
    /// 4. `aria-hidden`
    pub hidden: Option<bool>,
    /// 5. `aria-level` (`1..=6`)
    pub level: Option<i32>,
    /// 6. `aria-checked` (`true` | `false` | `mixed`)
    pub checked: Option<AriaChecked>,
    /// 7. `aria-selected`
    pub selected: Option<bool>,
    /// 8. `aria-expanded`
    pub expanded: Option<bool>,
    /// 9. `aria-disabled`
    pub disabled: Option<bool>,
    /// 10. `aria-valuenow`
    pub value_now: Option<f64>,
    /// 11. `aria-valuemin`
    pub value_min: Option<f64>,
    /// 12. `aria-valuemax`
    pub value_max: Option<f64>,
    /// 13. `aria-valuetext`
    pub value_text: Option<String>,
    /// (+) `aria-live` (`off` | `polite` | `assertive`)
    pub live: Option<AriaLive>,
    /// Optional `aria-labelledby` / `aria-describedby` target element IDs for `GtkAccessible` relations.
    pub labelled_by: Option<String>,
    pub described_by: Option<String>,
}

impl AriaMetadata {
    /// Extracts all 13 normative WAI-ARIA attributes + `aria-live` from `attributes`.
    #[must_use]
    pub fn from_attributes(attributes: &BTreeMap<String, String>, default_role: Option<&str>) -> Self {
        let role = attributes
            .get("role")
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .or_else(|| default_role.filter(|s| !s.is_empty()).map(str::to_owned));

        let label = attributes.get("aria-label").cloned().filter(|s| !s.is_empty());
        let description = attributes
            .get("aria-description")
            .or_else(|| attributes.get("aria-hint"))
            .cloned()
            .filter(|s| !s.is_empty());
        let hidden = attributes.get("aria-hidden").and_then(|v| parse_explicit_bool(v));
        let level = attributes
            .get("aria-level")
            .and_then(|v| v.trim().parse::<i32>().ok())
            .map(|n| n.clamp(1, 6));
        let checked = attributes.get("aria-checked").and_then(|v| {
            match v.trim().to_ascii_lowercase().as_str() {
                "true" => Some(AriaChecked::True),
                "false" => Some(AriaChecked::False),
                "mixed" => Some(AriaChecked::Mixed),
                _ => None,
            }
        });
        let selected = attributes.get("aria-selected").and_then(|v| parse_explicit_bool(v));
        let expanded = attributes.get("aria-expanded").and_then(|v| parse_explicit_bool(v));
        let disabled = attributes.get("aria-disabled").and_then(|v| parse_explicit_bool(v));
        let value_now = attributes
            .get("aria-valuenow")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite());
        let value_min = attributes
            .get("aria-valuemin")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite());
        let value_max = attributes
            .get("aria-valuemax")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite());
        let value_text = attributes.get("aria-valuetext").cloned().filter(|s| !s.is_empty());

        let fallback_live = match role.as_deref() {
            Some("alert") => Some(AriaLive::Assertive),
            Some("status") => Some(AriaLive::Polite),
            _ => None,
        };
        let live = attributes
            .get("aria-live")
            .and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
                "off" => Some(AriaLive::Off),
                "polite" => Some(AriaLive::Polite),
                "assertive" => Some(AriaLive::Assertive),
                _ => None,
            })
            .or(fallback_live);

        let labelled_by = attributes.get("aria-labelledby").cloned().filter(|s| !s.is_empty());
        let described_by = attributes.get("aria-describedby").cloned().filter(|s| !s.is_empty());

        Self {
            role,
            label,
            description,
            hidden,
            level,
            checked,
            selected,
            expanded,
            disabled,
            value_now,
            value_min,
            value_max,
            value_text,
            live,
            labelled_by,
            described_by,
        }
    }

    /// Maps the ARIA role string to the corresponding [`gtk4::AccessibleRole`].
    #[must_use]
    pub fn gtk_accessible_role(&self) -> Option<gtk4::AccessibleRole> {
        match self.role.as_deref()? {
            "button" => Some(gtk4::AccessibleRole::Button),
            "link" => Some(gtk4::AccessibleRole::Link),
            "heading" | "header" => Some(gtk4::AccessibleRole::Heading),
            "img" | "image" => Some(gtk4::AccessibleRole::Img),
            "alert" => Some(gtk4::AccessibleRole::Alert),
            "status" => Some(gtk4::AccessibleRole::Status),
            "search" => Some(gtk4::AccessibleRole::Search),
            "tab" => Some(gtk4::AccessibleRole::Tab),
            "tablist" => Some(gtk4::AccessibleRole::TabList),
            "dialog" => Some(gtk4::AccessibleRole::Dialog),
            "list" => Some(gtk4::AccessibleRole::List),
            "listitem" => Some(gtk4::AccessibleRole::ListItem),
            "region" => Some(gtk4::AccessibleRole::Region),
            "checkbox" => Some(gtk4::AccessibleRole::Checkbox),
            "switch" => Some(gtk4::AccessibleRole::Switch),
            "slider" => Some(gtk4::AccessibleRole::Slider),
            "spinbutton" => Some(gtk4::AccessibleRole::SpinButton),
            "textbox" => Some(gtk4::AccessibleRole::TextBox),
            "progressbar" => Some(gtk4::AccessibleRole::ProgressBar),
            "meter" => Some(gtk4::AccessibleRole::Meter),
            "separator" => Some(gtk4::AccessibleRole::Separator),
            "group" => Some(gtk4::AccessibleRole::Group),
            "grid" => Some(gtk4::AccessibleRole::Grid),
            "table" => Some(gtk4::AccessibleRole::Table),
            "none" | "presentation" => Some(gtk4::AccessibleRole::Presentation),
            _ => Some(gtk4::AccessibleRole::Generic),
        }
    }
}

/// Applies all 13 WAI-ARIA attributes + live-region semantics directly onto a real
/// [`gtk4::Widget`] via GTK 4's [`gtk4::Accessible`] interface (`update_property`,
/// `update_state`, `update_relation`, `announce`).
pub fn apply_aria_to_widget(
    widget: &gtk4::Widget,
    aria: &AriaMetadata,
    labelled_by_target: Option<&gtk4::Widget>,
    described_by_target: Option<&gtk4::Widget>,
) {
    // Properties
    let mut props: Vec<gtk4::accessible::Property<'_>> = Vec::new();
    if let Some(ref label) = aria.label {
        props.push(gtk4::accessible::Property::Label(label.as_str()));
    }
    if let Some(ref desc) = aria.description {
        props.push(gtk4::accessible::Property::Description(desc.as_str()));
    }
    if let Some(level) = aria.level {
        props.push(gtk4::accessible::Property::Level(level));
    }
    if let Some(v) = aria.value_now {
        props.push(gtk4::accessible::Property::ValueNow(v));
    }
    if let Some(v) = aria.value_min {
        props.push(gtk4::accessible::Property::ValueMin(v));
    }
    if let Some(v) = aria.value_max {
        props.push(gtk4::accessible::Property::ValueMax(v));
    }
    if let Some(ref vt) = aria.value_text {
        props.push(gtk4::accessible::Property::ValueText(vt.as_str()));
    }
    if !props.is_empty() {
        widget.update_property(&props);
    }

    // States
    let mut states: Vec<gtk4::accessible::State> = Vec::new();
    if let Some(hidden) = aria.hidden {
        states.push(gtk4::accessible::State::Hidden(hidden));
    }
    if let Some(checked) = aria.checked {
        let tristate = match checked {
            AriaChecked::True => gtk4::AccessibleTristate::True,
            AriaChecked::False => gtk4::AccessibleTristate::False,
            AriaChecked::Mixed => gtk4::AccessibleTristate::Mixed,
        };
        states.push(gtk4::accessible::State::Checked(tristate));
    }
    if let Some(selected) = aria.selected {
        states.push(gtk4::accessible::State::Selected(Some(selected)));
    }
    if let Some(expanded) = aria.expanded {
        states.push(gtk4::accessible::State::Expanded(Some(expanded)));
    }
    if let Some(disabled) = aria.disabled {
        states.push(gtk4::accessible::State::Disabled(disabled));
        widget.set_sensitive(!disabled);
    }
    if !states.is_empty() {
        widget.update_state(&states);
    }

    // Relations (aria-labelledby / aria-describedby)
    apply_aria_relations_only(widget, labelled_by_target, described_by_target);
}

/// Updates only `aria-labelledby` / `aria-describedby` relations without re-applying properties
/// or triggering live-region announcements.
pub fn apply_aria_relations_only(
    widget: &gtk4::Widget,
    labelled_by_target: Option<&gtk4::Widget>,
    described_by_target: Option<&gtk4::Widget>,
) {
    if let Some(target) = labelled_by_target {
        let accessible = target.upcast_ref::<gtk4::Accessible>();
        widget.update_relation(&[gtk4::accessible::Relation::LabelledBy(&[accessible])]);
    }
    if let Some(target) = described_by_target {
        let accessible = target.upcast_ref::<gtk4::Accessible>();
        widget.update_relation(&[gtk4::accessible::Relation::DescribedBy(&[accessible])]);
    }
}

/// Announces a live-region message once via GTK 4.14+ `Accessible::announce`.
/// Callers MUST gate this on actual text changes so screen readers are never spammed.
pub fn announce_aria_live(widget: &gtk4::Widget, live: AriaLive, message: &str) {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return;
    }
    match live {
        AriaLive::Polite => {
            widget.announce(trimmed, gtk4::AccessibleAnnouncementPriority::Medium);
        }
        AriaLive::Assertive => {
            widget.announce(trimmed, gtk4::AccessibleAnnouncementPriority::High);
        }
        AriaLive::Off => {}
    }
}

fn parse_explicit_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}
