//! The settings window. It shows the configuration file and edits it.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn,
    NSPopUpButton, NSScrollView, NSTableColumn, NSTableView, NSTableViewDataSource,
    NSTableViewDelegate, NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSBundle, NSIndexSet, NSString};
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use pastegate_core::{Direction, Kind, Policy, Preset};

use super::menu::{direction_name, policy_name};
use super::widgets::{
    Call, Place, bold, button, checkbox, choose, chosen, field, label, popup, rect, small, text,
};
use crate::command::POLICIES;
use crate::controller::Settings;
use crate::rules::{Edit, KINDS, RuleText};
use crate::status::size_text;

const WIDTH: f64 = 720.0;
const HEIGHT: f64 = 664.0;

/// Which control the user changed. The tag of the control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(isize)]
#[expect(missing_docs, reason = "the names say it")]
pub enum Control {
    Incoming,
    Outgoing,
    Preset,
    AskTimeout,
    Delay,
    Concealed,
    Login,
    ShowFile,
    AddRule,
    SaveRule,
    RemoveRule,
    RuleUp,
    RuleDown,
}

impl Control {
    const ALL: [Self; 13] = [
        Self::Incoming,
        Self::Outgoing,
        Self::Preset,
        Self::AskTimeout,
        Self::Delay,
        Self::Concealed,
        Self::Login,
        Self::ShowFile,
        Self::AddRule,
        Self::SaveRule,
        Self::RemoveRule,
        Self::RuleUp,
        Self::RuleDown,
    ];

    /// The control with this tag.
    pub fn from_tag(tag: isize) -> Option<Self> {
        Self::ALL.into_iter().find(|one| *one as isize == tag)
    }
}

const COLUMNS: [(&str, f64); 7] = [
    ("#", 18.0),
    ("Policy", 100.0),
    ("Direction", 104.0),
    ("Kind", 50.0),
    ("App", 136.0),
    ("Size", 90.0),
    ("Pattern", 60.0),
];

/// The window and its controls.
pub struct SettingsWindow {
    /// The window.
    pub window: Retained<NSWindow>,
    /// What is shown.
    pub settings: Settings,
    defaults: [Retained<NSPopUpButton>; 2],
    preset: Retained<NSPopUpButton>,
    ask_timeout: Retained<NSTextField>,
    delay: Retained<NSTextField>,
    concealed: Retained<NSButton>,
    login: Retained<NSButton>,
    login_note: Retained<NSTextField>,
    table: Retained<NSTableView>,
    rule: RuleForm,
    message: Retained<NSTextField>,
}

struct RuleForm {
    direction: Retained<NSPopUpButton>,
    kind: Retained<NSPopUpButton>,
    policy: Retained<NSPopUpButton>,
    app: Retained<NSTextField>,
    min: Retained<NSTextField>,
    max: Retained<NSTextField>,
    pattern: Retained<NSTextField>,
}

impl SettingsWindow {
    /// Builds the window. `target` gets `settingChanged:` from every control, and
    /// it feeds the table.
    pub fn new<T>(mtm: MainThreadMarker, target: &T) -> Self
    where
        T: NSTableViewDataSource + NSTableViewDelegate + objc2::Message + AsRef<AnyObject>,
    {
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable;
        // SAFETY: the window is not released when it closes, see the next line.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(0.0, 0.0, WIDTH, HEIGHT),
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: `Retained` keeps the window, so AppKit must not free it.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&text("PasteGate Settings"));
        window.center();

        let view = window.contentView().expect("a window has a view");
        let place = Place { height: HEIGHT };
        let call = |control: Control| Call {
            target: target.as_ref(),
            action: sel!(settingChanged:),
            tag: control as isize,
        };
        let build = Builder { mtm, view, place };

        build.heading("Copies", 14.0);
        let policies = || POLICIES.map(policy_name);
        let mut top = 38.0;
        let defaults = [
            (Direction::Incoming, Control::Incoming),
            (Direction::Outgoing, Control::Outgoing),
        ]
        .map(|(direction, control)| {
            build.label(direction_name(direction), 20.0, top + 4.0, 150.0);
            let frame = place.at(170.0, top, 170.0, 26.0);
            let one = build.add(popup(mtm, policies(), frame, Some(call(control))));
            top += 30.0;
            one
        });
        build.label("Preset", 370.0, 42.0, 60.0);
        let titles = std::iter::once("Choose…").chain(Preset::ALL.map(Preset::name));
        let frame = place.at(430.0, 38.0, 190.0, 26.0);
        let preset = build.add(popup(mtm, titles, frame, Some(call(Control::Preset))));

        build.label("Block a prompt after", 20.0, 106.0, 150.0);
        let frame = place.at(172.0, 103.0, 60.0, 22.0);
        let ask_timeout = build.add(field(mtm, frame, Some(call(Control::AskTimeout))));
        build.label("seconds", 238.0, 106.0, 60.0);
        build.label("Length of a delay", 20.0, 134.0, 150.0);
        let frame = place.at(172.0, 131.0, 60.0, 22.0);
        let delay = build.add(field(mtm, frame, Some(call(Control::Delay))));
        build.label("seconds", 238.0, 134.0, 60.0);

        let frame = place.at(18.0, 164.0, WIDTH - 40.0, 20.0);
        let concealed = build.add(checkbox(
            mtm,
            "Let content cross that an app marked as secret or temporary",
            frame,
            call(Control::Concealed),
        ));
        build.note(
            "Password managers use these marks. With this on, a password can reach your other devices.",
            186.0,
        );
        let frame = place.at(18.0, 208.0, 180.0, 20.0);
        let login = build.add(checkbox(mtm, "Open at login", frame, call(Control::Login)));
        let login_note = build.label("", 200.0, 211.0, WIDTH - 220.0);
        small(&login_note);

        build.heading("Rules", 244.0);
        build.note(
            "The first rule that fits decides, before a timed window and before the policy above.",
            264.0,
        );
        let table = build.table(target, place.at(20.0, 284.0, WIDTH - 40.0, 130.0));
        for (title, x, width, control) in [
            ("Remove", 16.0, 84.0, Control::RemoveRule),
            ("Move Up", 106.0, 90.0, Control::RuleUp),
            ("Move Down", 202.0, 104.0, Control::RuleDown),
        ] {
            let frame = place.at(x, 418.0, width, 28.0);
            build.add(button(mtm, title, frame, call(control)));
        }

        let rule = build.rule_form();
        for (title, x, width, control) in [
            ("Add as New Rule", 16.0, 140.0, Control::AddRule),
            ("Change Selected Rule", 162.0, 170.0, Control::SaveRule),
        ] {
            let frame = place.at(x, 552.0, width, 28.0);
            build.add(button(mtm, title, frame, call(control)));
        }

        let message = build.label("", 20.0, 588.0, WIDTH - 160.0);
        message.setFrame(place.at(20.0, 588.0, WIDTH - 160.0, 48.0));
        let frame = place.at(WIDTH - 130.0, 588.0, 112.0, 28.0);
        build.add(button(mtm, "Show File", frame, call(Control::ShowFile)));
        build.note(
            "A change of a policy or a rule drops a copy that waits for it. Copy it again then.",
            642.0,
        );

        Self {
            window,
            settings: Settings::default(),
            defaults,
            preset,
            ask_timeout,
            delay,
            concealed,
            login,
            login_note,
            table,
            rule,
            message,
        }
    }

    /// Shows the file as it is now.
    pub fn show(&mut self, settings: &Settings) {
        self.settings = settings.clone();
        match &settings.error {
            Some(error) => self.say(&format!(
                "The file is not valid. The last valid settings stay in use.\n{error}"
            )),
            None => self.say(""),
        }
        if let Some(valid) = &settings.valid {
            for (popup, direction) in self.defaults.iter().zip(Direction::ALL) {
                let policy = *valid.defaults.get(direction);
                choose(popup, place_in(&POLICIES, policy));
            }
            self.ask_timeout
                .setStringValue(&text(&valid.ask_timeout.to_string()));
            self.delay.setStringValue(&text(&valid.delay.to_string()));
            self.concealed.setState(if valid.allow_concealed {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
        let selected = self.table.selectedRow();
        super::ROWS.set(self.rules().to_vec());
        self.table.reloadData();
        if let Ok(row) = usize::try_from(selected)
            && row < self.rules().len()
        {
            self.select(row);
        }
    }

    /// Shows a problem in red, or nothing.
    pub fn say(&self, problem: &str) {
        self.message.setTextColor(Some(&NSColor::systemRedColor()));
        self.message.setStringValue(&text(problem));
    }

    /// The change of the file that a control stands for. `Ok(None)` when there is
    /// nothing to change.
    pub fn edit_for(&self, control: Control) -> Result<Option<Edit>, String> {
        let valid = self.settings.valid.as_ref();
        let edit = match control {
            Control::Incoming | Control::Outgoing => {
                let (popup, direction) = if control == Control::Incoming {
                    (&self.defaults[0], Direction::Incoming)
                } else {
                    (&self.defaults[1], Direction::Outgoing)
                };
                Edit::Default(direction, POLICIES[chosen(popup)])
            }
            Control::Preset => {
                let place = chosen(&self.preset);
                choose(&self.preset, 0);
                match place.checked_sub(1).and_then(|at| Preset::ALL.get(at)) {
                    Some(preset) => Edit::Preset(*preset),
                    None => return Ok(None),
                }
            }
            // These also come when the user only leaves the field.
            Control::AskTimeout => {
                let seconds = number(&self.ask_timeout)?.ok_or("the time is missing")?;
                if valid.is_some_and(|valid| valid.ask_timeout == seconds) {
                    return Ok(None);
                }
                Edit::AskTimeout(seconds)
            }
            Control::Delay => {
                let seconds = number(&self.delay)?.ok_or("the time is missing")?;
                if valid.is_some_and(|valid| valid.delay == seconds) {
                    return Ok(None);
                }
                Edit::Delay(seconds)
            }
            Control::Concealed => {
                Edit::AllowConcealed(self.concealed.state() == NSControlStateValueOn)
            }
            Control::AddRule => Edit::AddRule(self.rule.read()?),
            Control::SaveRule => {
                let (row, old) = self.selected()?;
                Edit::ChangeRule(row, old, self.rule.read()?)
            }
            Control::RemoveRule => {
                let (row, old) = self.selected()?;
                Edit::RemoveRule(row, old)
            }
            Control::RuleDown => {
                let (row, old) = self.selected()?;
                if row + 1 == self.rules().len() {
                    return Ok(None);
                }
                Edit::MoveRuleDown(row, old)
            }
            Control::RuleUp => {
                let (row, _) = self.selected()?;
                let Some(above) = row.checked_sub(1) else {
                    return Ok(None);
                };
                Edit::MoveRuleDown(above, self.rules()[above].clone())
            }
            Control::Login | Control::ShowFile => return Ok(None),
        };
        Ok(Some(edit))
    }

    /// After a rule moved, it stays the selected one.
    pub fn follow(&self, control: Control) {
        let row = usize::try_from(self.table.selectedRow()).unwrap_or(0);
        match control {
            Control::RuleUp => self.select(row.saturating_sub(1)),
            Control::RuleDown => self.select((row + 1).min(self.rules().len().saturating_sub(1))),
            _ => {}
        }
    }

    /// Selects a rule in the table.
    pub fn select(&self, row: usize) {
        self.table
            .selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row), false);
    }

    /// Copies the selected rule into the form.
    pub fn show_selected(&self) {
        if let Ok((_, rule)) = self.selected() {
            self.rule.show(&rule);
        }
    }

    fn selected(&self) -> Result<(usize, RuleText), String> {
        usize::try_from(self.table.selectedRow())
            .ok()
            .and_then(|row| Some((row, self.rules().get(row)?.clone())))
            .ok_or_else(|| "Select a rule in the list first.".to_owned())
    }

    /// The rules in the table.
    pub fn rules(&self) -> &[RuleText] {
        self.settings
            .valid
            .as_ref()
            .map_or(&[], |valid| &valid.rules)
    }

    /// Whether the user wants PasteGate to open at login.
    pub fn wants_login(&self) -> bool {
        self.login.state() == NSControlStateValueOn
    }

    /// Shows what macOS says about the login item.
    pub fn show_login(&self, login: &Login) {
        self.login.setEnabled(*login != Login::NoBundle);
        let on = matches!(login, Login::On | Login::Unapproved);
        self.login.setState(if on {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        self.login_note.setStringValue(&text(match login {
            Login::NoBundle => "Works only in PasteGate.app.",
            Login::Unapproved => "Allow it in System Settings, General, Login Items.",
            Login::Refused(_) => "macOS did not change it.",
            Login::On | Login::Off => "",
        }));
        if let Login::Refused(problem) = login {
            self.say(problem);
        }
    }
}

/// The login item. macOS keeps this setting, not our file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Login {
    /// Not started from an app bundle.
    NoBundle,
    /// It does not open at login.
    Off,
    /// It opens at login.
    On,
    /// The user has to allow it in the System Settings.
    Unapproved,
    /// macOS did not do it.
    Refused(String),
}

/// Reads the login item, after it was switched if `switch` says so. The answer
/// comes from another process and can take many seconds, so never call this on
/// the main thread.
pub fn login_item(switch: Option<bool>) -> Login {
    if NSBundle::mainBundle().bundleIdentifier().is_none() {
        return Login::NoBundle;
    }
    // SAFETY: the calls have no conditions.
    let (service, result) = unsafe {
        let service = SMAppService::mainAppService();
        let result = match switch {
            None => Ok(()),
            Some(true) => service.registerAndReturnError(),
            Some(false) => service.unregisterAndReturnError(),
        };
        (service, result)
    };
    // SAFETY: as above.
    let status = unsafe { service.status() };
    match (status, result) {
        // Registering also "fails" when only the user is missing.
        (SMAppServiceStatus::RequiresApproval, _) => Login::Unapproved,
        (_, Err(error)) => Login::Refused(error.localizedDescription().to_string()),
        (SMAppServiceStatus::Enabled, _) => Login::On,
        _ => Login::Off,
    }
}

/// The text of one cell.
pub fn rule_cell(rule: &RuleText, column: &str, row: usize) -> String {
    match column {
        "#" => (row + 1).to_string(),
        "Direction" => rule.direction.map_or("Both", direction_name).to_owned(),
        "Kind" => rule.kind.map_or("Any", kind_name).to_owned(),
        "App" => rule.app.clone().unwrap_or_else(|| "Any".to_owned()),
        "Size" => match (rule.min_bytes, rule.max_bytes) {
            (None, None) => "Any".to_owned(),
            (Some(min), None) => format!("from {}", size_text(min)),
            (None, Some(max)) => format!("to {}", size_text(max)),
            (Some(min), Some(max)) => format!("{min} to {max}"),
        },
        "Pattern" => rule.pattern.clone().unwrap_or_default(),
        _ => policy_name(rule.policy).to_owned(),
    }
}

impl RuleForm {
    fn read(&self) -> Result<RuleText, String> {
        let some = |field: &NSTextField| {
            let text = field.stringValue().to_string();
            (!text.is_empty()).then_some(text)
        };
        Ok(RuleText {
            direction: after_any(&Direction::ALL, &self.direction),
            kind: after_any(&KINDS, &self.kind),
            app: some(&self.app).map(|app| app.trim().to_owned()),
            min_bytes: number(&self.min)?,
            max_bytes: number(&self.max)?,
            pattern: some(&self.pattern),
            policy: POLICIES[chosen(&self.policy)],
        })
    }

    fn show(&self, rule: &RuleText) {
        let after = |place: Option<usize>| place.map_or(0, |place| place + 1);
        let direction = rule.direction.map(|one| place_in(&Direction::ALL, one));
        choose(&self.direction, after(direction));
        choose(
            &self.kind,
            after(rule.kind.map(|one| place_in(&KINDS, one))),
        );
        choose(&self.policy, place_in(&POLICIES, rule.policy));
        let show = |field: &NSTextField, value: Option<String>| {
            field.setStringValue(&text(&value.unwrap_or_default()));
        };
        show(&self.app, rule.app.clone());
        show(&self.min, rule.min_bytes.map(|size| size.to_string()));
        show(&self.max, rule.max_bytes.map(|size| size.to_string()));
        show(&self.pattern, rule.pattern.clone());
    }
}

/// The first title of these menus is "Any".
fn after_any<T: Copy>(all: &[T], popup: &NSPopUpButton) -> Option<T> {
    all.get(chosen(popup).checked_sub(1)?).copied()
}

fn place_in<T: PartialEq>(all: &[T], one: T) -> usize {
    all.iter().position(|other| *other == one).unwrap_or(0)
}

fn number(field: &NSTextField) -> Result<Option<u64>, String> {
    parse_number(&field.stringValue().to_string())
}

fn parse_number(text: &str) -> Result<Option<u64>, String> {
    match text.trim() {
        "" => Ok(None),
        digits => digits
            .parse()
            .map(Some)
            .map_err(|_| format!("This is not a whole number: {digits}")),
    }
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => "Text",
        Kind::Link => "Link",
        Kind::Image => "Image",
        Kind::File => "File",
        Kind::Other => "Other",
    }
}

struct Builder {
    mtm: MainThreadMarker,
    view: Retained<NSView>,
    place: Place,
}

impl Builder {
    fn add<V: AsRef<NSView> + objc2::Message>(&self, part: Retained<V>) -> Retained<V> {
        self.view.addSubview((*part).as_ref());
        part
    }

    fn label(&self, title: &str, x: f64, top: f64, width: f64) -> Retained<NSTextField> {
        self.add(label(self.mtm, title, self.place.at(x, top, width, 18.0)))
    }

    fn heading(&self, title: &str, top: f64) {
        bold(&self.label(title, 20.0, top, 200.0));
    }

    fn note(&self, title: &str, top: f64) {
        small(&self.label(title, 20.0, top, WIDTH - 40.0));
    }

    fn table<T>(&self, target: &T, frame: objc2_foundation::NSRect) -> Retained<NSTableView>
    where
        T: NSTableViewDataSource + NSTableViewDelegate + objc2::Message,
    {
        let mtm = self.mtm;
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
        scroll.setHasVerticalScroller(true);
        let table = NSTableView::initWithFrame(NSTableView::alloc(mtm), scroll.bounds());
        for (name, width) in COLUMNS {
            let column = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &text(name));
            column.setTitle(&text(name));
            column.setWidth(width);
            column.setEditable(false);
            table.addTableColumn(&column);
        }
        // SAFETY: the target is the one app-wide object, which is never freed.
        unsafe {
            table.setDataSource(Some(ProtocolObject::from_ref(target)));
            table.setDelegate(Some(ProtocolObject::from_ref(target)));
        }
        scroll.setDocumentView(Some(&table));
        self.add(scroll);
        table
    }

    fn rule_form(&self) -> RuleForm {
        let (mtm, place) = (self.mtm, self.place);
        let any = |titles: Vec<&'static str>| std::iter::once("Any").chain(titles);
        let popup_at = |title: &str, x: f64, titles: Vec<&'static str>| {
            self.label(title, x, 456.0, 80.0);
            self.add(popup(
                mtm,
                titles,
                place.at(x + 76.0, 452.0, 120.0, 26.0),
                None,
            ))
        };
        let direction = popup_at(
            "Direction",
            20.0,
            any(Direction::ALL.map(direction_name).to_vec()).collect(),
        );
        let kind = popup_at("Kind", 226.0, any(KINDS.map(kind_name).to_vec()).collect());
        let policy = popup_at("Policy", 424.0, POLICIES.map(policy_name).to_vec());
        choose(&policy, place_in(&POLICIES, Policy::Never));
        let field_at = |title: &str, x: f64, top: f64, width: f64, hint: &str| {
            self.label(title, x, top + 3.0, 76.0);
            let one = self.add(field(mtm, place.at(x + 78.0, top, width, 22.0), None));
            one.setPlaceholderString(Some(&NSString::from_str(hint)));
            one
        };
        RuleForm {
            direction,
            kind,
            policy,
            app: field_at("App", 20.0, 486.0, 250.0, "bundle id, From this Mac only"),
            min: field_at("From bytes", 366.0, 486.0, 82.0, "any"),
            max: field_at("To bytes", 544.0, 486.0, 78.0, "any"),
            pattern: field_at(
                "Pattern",
                20.0,
                516.0,
                WIDTH - 40.0 - 78.0,
                "regular expression, for text and links",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_control_has_its_own_tag() {
        for control in Control::ALL {
            assert_eq!(Control::from_tag(control as isize), Some(control));
        }
        assert_eq!(Control::from_tag(99), None);
    }

    #[test]
    fn numbers_are_whole_or_missing() {
        assert_eq!(parse_number(" 12 "), Ok(Some(12)));
        assert_eq!(parse_number(""), Ok(None));
        assert!(parse_number("-1").is_err());
        assert!(parse_number("1.5").is_err());
    }

    #[test]
    fn a_rule_in_words() {
        let rule = RuleText {
            direction: Some(Direction::Outgoing),
            kind: None,
            app: None,
            min_bytes: Some(10),
            max_bytes: None,
            pattern: Some("x".into()),
            policy: Policy::Ask,
        };
        let cells = COLUMNS.map(|(name, _)| rule_cell(&rule, name, 0));
        assert_eq!(
            cells,
            [
                "1",
                "Ask",
                "From this Mac",
                "Any",
                "Any",
                "from 10 bytes",
                "x"
            ]
        );
    }
}
