//! The menu bar icon, its menu, the prompts and the settings window. All of it
//! runs on the main thread and only sends messages to the controller.

pub mod menu;
pub mod prompt;
pub mod settings;
mod widgets;

use std::cell::RefCell;
use std::sync::mpsc::Sender;
use std::{fs, process, thread};

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationPolicy,
    NSApplicationDelegate, NSApplicationTerminateReply, NSControlStateValueOn,
    NSControlTextEditingDelegate, NSImage, NSMenu, NSMenuDelegate, NSMenuItem, NSStatusBar,
    NSStatusItem, NSTableColumn, NSTableView, NSTableViewDataSource, NSTableViewDelegate,
    NSVariableStatusItemLength, NSWorkspace, NSWorkspaceDidWakeNotification,
};
use objc2_foundation::{
    NSArray, NSInteger, NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol,
    NSRunLoop, NSRunLoopCommonModes, NSString, NSSystemClockDidChangeNotification, NSTimer, NSURL,
};
use pastegate_core::{Direction, ItemId};

use crate::command::Command;
use crate::controller::{Message, Prompt, Reply, Screen, Settings};
use crate::paths::Paths;
use crate::rules::Edit;
use crate::status::Status;
use crate::{runner, socket};
use menu::{Action, Entry};
use prompt::PromptPanel;
use settings::{Control, SettingsWindow, login_item};
use widgets::{field, rect, text};

thread_local! {
    /// Lives on the main thread only.
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Everything on the screen.
pub struct Ui {
    mtm: MainThreadMarker,
    paths: Paths,
    target: Retained<Target>,
    messages: Option<Sender<Message>>,
    item: Option<Retained<NSStatusItem>>,
    /// The menu of the icon.
    pub menu: Retained<NSMenu>,
    /// What the tag of a menu item stands for.
    actions: Vec<Action>,
    status: Option<Status>,
    settings: Settings,
    /// The settings window, after it was opened once.
    pub window: Option<SettingsWindow>,
    /// The prompts, oldest first.
    pub prompts: Vec<PromptPanel>,
    last_tag: isize,
    timer: Option<Retained<NSTimer>>,
}

/// Runs the app until the user quits.
pub fn run(paths: Paths) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("the app needs the main thread")?;
    let problem = |error: std::io::Error| format!("PasteGate cannot start: {error}");
    let lock = paths.take().map_err(problem)?;
    let _lock = lock.ok_or("PasteGate is already running, or `pastegate check` or `reset` is")?;
    let first_run = paths.is_first_run();
    let signals = runner::block_signals();

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    install(mtm, paths.clone(), true);
    let messages = runner::start(paths.clone(), first_run, MainScreen).map_err(problem)?;
    runner::quit_on_signal(signals, messages.clone()).map_err(problem)?;
    socket::serve(&paths.socket(), messages.clone()).map_err(problem)?;
    with(|ui| ui.messages = Some(messages));
    app.run();
    Ok(())
}

/// Makes the user interface of this thread. Without `icon` nothing is in the
/// menu bar.
pub fn install(mtm: MainThreadMarker, paths: Paths, icon: bool) {
    let target = Target::new(mtm);
    let app = NSApplication::sharedApplication(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    app.setMainMenu(Some(&edit_menu(mtm)));
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    menu.setDelegate(Some(ProtocolObject::from_ref(&*target)));
    let item = icon.then(|| {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        item.setMenu(Some(&menu));
        item
    });
    watch_clock(&target);
    UI.with_borrow_mut(|ui| {
        *ui = Some(Ui {
            mtm,
            paths,
            target,
            messages: None,
            item,
            menu,
            actions: Vec::new(),
            status: None,
            settings: Settings::default(),
            window: None,
            prompts: Vec::new(),
            last_tag: 0,
            timer: None,
        });
    });
}

/// Uses the user interface. Nothing in `work` may wait for the user, because
/// AppKit would then call back while it is in use.
pub fn with<T>(work: impl FnOnce(&mut Ui) -> T) -> Option<T> {
    UI.with(|ui| ui.try_borrow_mut().ok()?.as_mut().map(work))
}

/// Without this menu, Command-V does nothing in the settings window.
fn edit_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let edit = NSMenu::new(mtm);
    for (title, action, key) in [
        ("Undo", sel!(undo:), "z"),
        ("Cut", sel!(cut:), "x"),
        ("Copy", sel!(copy:), "c"),
        ("Paste", sel!(paste:), "v"),
        ("Select All", sel!(selectAll:), "a"),
        ("Close", sel!(performClose:), "w"),
    ] {
        // SAFETY: these are actions of AppKit, for whatever has the focus.
        unsafe {
            edit.addItemWithTitle_action_keyEquivalent(&text(title), Some(action), &text(key));
        }
    }
    let all = NSMenu::new(mtm);
    let item = NSMenuItem::new(mtm);
    item.setSubmenu(Some(&edit));
    all.addItem(&item);
    all
}

fn watch_clock(target: &Target) {
    // SAFETY: the target is never freed and has the action. The names are
    // constants that the frameworks set up when they load.
    unsafe {
        NSWorkspace::sharedWorkspace()
            .notificationCenter()
            .addObserver_selector_name_object(
                target,
                sel!(clockChanged:),
                Some(NSWorkspaceDidWakeNotification),
                None,
            );
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            target,
            sel!(clockChanged:),
            Some(NSSystemClockDidChangeNotification),
            None,
        );
    }
}

/// Brings what the controller shows to the main thread. This also works while a
/// menu is open.
struct MainScreen;

fn on_main(work: impl FnOnce(&mut Ui) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        with(work);
    });
}

/// Shows the login item when macOS answers.
fn ask_login(switch: Option<bool>) {
    let ask = move || {
        let login = login_item(switch);
        on_main(move |ui| {
            if let Some(window) = &ui.window {
                window.show_login(&login);
            }
        });
    };
    // Without a thread the checkbox keeps its state, which is still true.
    let _ = thread::Builder::new()
        .name("pastegate-login".to_owned())
        .spawn(ask);
}

impl Screen for MainScreen {
    fn show(&mut self, status: Status, settings: Settings) {
        on_main(move |ui| ui.show(status, &settings));
    }
    fn prompt(&mut self, prompt: Prompt) {
        on_main(move |ui| ui.prompt(prompt));
    }
    fn close_prompt(&mut self, id: ItemId) {
        on_main(move |ui| ui.close_prompt(id));
    }
    fn finished(&mut self) {
        on_main(|ui| {
            let _ = fs::remove_file(ui.paths.socket());
            process::exit(0);
        });
    }
}

impl Ui {
    /// Shows the state.
    pub fn show(&mut self, status: Status, settings: &Settings) {
        if let Some(button) = self.item.as_ref().and_then(|item| item.button(self.mtm)) {
            let (symbol, words) = menu::icon(status.look());
            button.setImage(icon_image(symbol, words).as_deref());
            button.setToolTip(Some(&text(words)));
        }
        self.status = Some(status);
        if self.settings != *settings {
            self.settings = settings.clone();
            if let Some(window) = &mut self.window {
                window.show(settings);
            }
        }
    }

    /// Fills the menu. This happens each time it opens.
    pub fn fill_menu(&mut self) {
        self.menu.removeAllItems();
        self.actions.clear();
        let entries = self.status.as_ref().map(menu::entries).unwrap_or_default();
        let menu = self.menu.clone();
        self.add_entries(&menu, entries);
    }

    fn add_entries(&mut self, menu: &NSMenu, entries: Vec<Entry>) {
        for entry in entries {
            let item = match entry {
                Entry::Line => NSMenuItem::separatorItem(self.mtm),
                Entry::Text(title) => {
                    let item = NSMenuItem::new(self.mtm);
                    item.setTitle(&text(&title));
                    item.setEnabled(false);
                    item
                }
                Entry::More(title, more) => {
                    let item = NSMenuItem::new(self.mtm);
                    item.setTitle(&text(&title));
                    let submenu = NSMenu::new(self.mtm);
                    submenu.setAutoenablesItems(false);
                    self.add_entries(&submenu, more);
                    item.setSubmenu(Some(&submenu));
                    item
                }
                Entry::Item {
                    title,
                    action,
                    checked,
                } => {
                    let item = NSMenuItem::new(self.mtm);
                    item.setTitle(&text(&title));
                    item.setTag(isize::try_from(self.actions.len()).unwrap_or(-1));
                    self.actions.push(action);
                    if checked {
                        item.setState(NSControlStateValueOn);
                    }
                    // SAFETY: the target is never freed and has the action.
                    unsafe {
                        item.setTarget(Some(&self.target));
                        item.setAction(Some(sel!(menuItem:)));
                    }
                    item
                }
            };
            menu.addItem(&item);
        }
    }

    /// Shows a prompt, or newer facts in it.
    pub fn prompt(&mut self, prompt: Prompt) {
        if let Some(panel) = self.prompts.iter_mut().find(|p| p.prompt.id == prompt.id) {
            return panel.update(prompt);
        }
        self.last_tag += 1;
        let mut panel = PromptPanel::new(self.mtm, &self.target, prompt, self.last_tag);
        let above = self.prompts.iter().map(PromptPanel::room).sum();
        panel.show(self.mtm, above);
        self.prompts.push(panel);
        if self.timer.is_none() {
            // SAFETY: the target is never freed and has the action.
            let timer = unsafe {
                NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                    0.25,
                    &self.target,
                    sel!(countDown:),
                    None,
                    true,
                )
            };
            // SAFETY: a constant that Foundation sets up when it loads.
            unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
            self.timer = Some(timer);
        }
    }

    /// Takes a prompt away. The others move up, so that the next one does not
    /// cover them.
    pub fn close_prompt(&mut self, id: ItemId) {
        let before = self.prompts.len();
        self.prompts.retain(|panel| {
            if panel.prompt.id == id {
                panel.close();
            }
            panel.prompt.id != id
        });
        if self.prompts.len() != before {
            let mut above = 0.0;
            for panel in &mut self.prompts {
                panel.put(self.mtm, above);
                above += panel.room();
            }
        }
        if self.prompts.is_empty()
            && let Some(timer) = self.timer.take()
        {
            timer.invalidate();
        }
    }

    /// Opens the settings window.
    pub fn open_settings(&mut self) {
        let window = self
            .window
            .get_or_insert_with(|| SettingsWindow::new(self.mtm, &*self.target));
        window.show(&self.settings);
        window.window.makeKeyAndOrderFront(None);
        ask_login(None);
        come_forward(self.mtm);
    }

    fn send(&self, message: Message) {
        if let Some(messages) = &self.messages {
            // It fails only when the app ends anyway.
            let _ = messages.send(message);
        }
    }

    /// A command from the menu. A refusal goes into an alert.
    fn command(&self, command: Command) {
        let reply: Reply = Box::new(|result| {
            if let Err(problem) = result {
                DispatchQueue::main().exec_async(move || alert(&problem));
            }
        });
        self.send(Message::Command(command, reply));
    }

    /// An edit from the settings window. A refusal is shown there.
    fn edit(&self, edit: Edit, control: Control) {
        let reply: Reply = Box::new(move |result| {
            on_main(move |ui| {
                let settings = ui.settings.clone();
                if let Some(window) = &mut ui.window {
                    match result {
                        Ok(_) => window.follow(control),
                        Err(problem) => {
                            // Back to what the file says.
                            window.show(&settings);
                            window.say(&problem);
                        }
                    }
                }
            });
        });
        self.send(Message::Edit(edit, reply));
    }

    fn setting_changed(&mut self, control: Control) {
        let Some(window) = &self.window else { return };
        match control {
            Control::Login => ask_login(Some(window.wants_login())),
            Control::ShowFile => {
                let file = NSURL::fileURLWithPath(&text(&self.paths.config().to_string_lossy()));
                NSWorkspace::sharedWorkspace()
                    .activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[file]));
            }
            _ => match window.edit_for(control) {
                Ok(Some(edit)) => self.edit(edit, control),
                Ok(None) => {}
                Err(problem) => window.say(&problem),
            },
        }
    }

    fn answer(&self, tag: isize, message: impl FnOnce(ItemId) -> Message) {
        if let Some(panel) = self.prompts.iter().find(|panel| panel.tag == tag)
            && panel.is_answerable()
        {
            self.send(message(panel.prompt.id));
        }
    }
}

/// A template image, so macOS draws it dark in a light menu bar and light in a
/// dark one.
pub fn icon_image(symbol: &str, words: &str) -> Option<Retained<NSImage>> {
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &text(symbol),
        Some(&text(words)),
    )?;
    image.setTemplate(true);
    Some(image)
}

/// Makes this app the active one.
#[expect(
    deprecated,
    reason = "the new method needs macOS 14, and the app runs on 13"
)]
fn come_forward(mtm: MainThreadMarker) {
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
}

fn alert(problem: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&text("PasteGate did not do that"));
    alert.setInformativeText(&text(problem));
    come_forward(mtm);
    alert.runModal();
}

/// Asks for the length of a timed window. This waits for the user, so it must
/// not run inside [`with`].
fn ask_minutes(mtm: MainThreadMarker, direction: Direction) -> Option<u64> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&text(&format!(
        "{}: let every copy cross for how many minutes?",
        menu::direction_name(direction)
    )));
    alert.setInformativeText(&text(
        "From 1 to 1440. Rules still apply. The time also ends when the Mac restarts.",
    ));
    alert.addButtonWithTitle(&text("Open"));
    alert.addButtonWithTitle(&text("Cancel"));
    let minutes = field(mtm, rect(0.0, 0.0, 80.0, 24.0), None);
    minutes.setStringValue(&text("30"));
    alert.setAccessoryView(Some(&minutes));
    alert.window().setInitialFirstResponder(Some(&minutes));
    come_forward(mtm);
    (alert.runModal() == NSAlertFirstButtonReturn)
        // 0 is refused by the controller, which explains the limits.
        .then(|| {
            minutes
                .stringValue()
                .to_string()
                .trim()
                .parse()
                .unwrap_or(0)
        })
}

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PasteGateTarget"]
    /// Gets every action and notification of AppKit.
    pub struct Target;

    // SAFETY: the protocol has no rules of its own.
    unsafe impl NSObjectProtocol for Target {}

    // SAFETY: the method has the signature that the protocol declares.
    unsafe impl NSApplicationDelegate for Target {
        /// A logout also ends here. macOS waits until the gates are back.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            with(|ui| ui.send(Message::Quit));
            NSApplicationTerminateReply::TerminateLater
        }
    }

    // SAFETY: the method has the signature that the protocol declares.
    unsafe impl NSMenuDelegate for Target {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, _menu: &NSMenu) {
            with(Ui::fill_menu);
        }
    }

    // SAFETY: every method of the protocol is optional.
    unsafe impl NSControlTextEditingDelegate for Target {}

    // SAFETY: the method has the signature that the protocol declares.
    unsafe impl NSTableViewDelegate for Target {
        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_changed(&self, _notification: &NSNotification) {
            // It also comes when our own code selects a row, and then `UI` is in
            // use. So it always waits for its turn.
            on_main(|ui| {
                if let Some(window) = &ui.window {
                    window.show_selected();
                }
            });
        }
    }

    // SAFETY: the methods have the signatures that the protocol declares.
    unsafe impl NSTableViewDataSource for Target {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table: &NSTableView) -> NSInteger {
            ROWS.with_borrow(|rows| NSInteger::try_from(rows.len()).unwrap_or(0))
        }

        #[unsafe(method_id(tableView:objectValueForTableColumn:row:))]
        fn value(
            &self,
            _table: &NSTableView,
            column: Option<&NSTableColumn>,
            row: NSInteger,
        ) -> Option<Retained<AnyObject>> {
            let cell = column.and_then(|column| {
                let row = usize::try_from(row).ok()?;
                let name = column.identifier().to_string();
                ROWS.with_borrow(|rows| Some(settings::rule_cell(rows.get(row)?, &name, row)))
            });
            cell.map(|cell| NSString::from_str(&cell).into())
        }
    }

    impl Target {
        #[unsafe(method(menuItem:))]
        fn menu_item(&self, item: &NSMenuItem) {
            let action = with(|ui| {
                let place = usize::try_from(item.tag()).ok()?;
                ui.actions.get(place).copied()
            });
            match action.flatten() {
                Some(Action::Do(command)) => {
                    with(|ui| ui.command(command));
                }
                Some(Action::CustomWindow(direction)) => {
                    if let Some(minutes) = ask_minutes(self.mtm(), direction) {
                        let direction = Some(direction);
                        with(|ui| ui.command(Command::Open { direction, minutes }));
                    }
                }
                Some(Action::Settings) => {
                    with(Ui::open_settings);
                }
                Some(Action::Quit) => {
                    with(|ui| ui.send(Message::Quit));
                }
                None => {}
            }
        }

        #[unsafe(method(settingChanged:))]
        fn setting_changed(&self, sender: &objc2_app_kit::NSControl) {
            if let Some(control) = Control::from_tag(sender.tag()) {
                with(|ui| ui.setting_changed(control));
            }
        }

        #[unsafe(method(promptAllow:))]
        fn prompt_allow(&self, sender: &objc2_app_kit::NSControl) {
            with(|ui| ui.answer(sender.tag(), Message::Allow));
        }

        #[unsafe(method(promptBlock:))]
        fn prompt_block(&self, sender: &objc2_app_kit::NSControl) {
            with(|ui| ui.answer(sender.tag(), Message::Block));
        }

        #[unsafe(method(promptPreview:))]
        fn prompt_preview(&self, sender: &objc2_app_kit::NSControl) {
            let tag = sender.tag();
            with(|ui| {
                ui.answer(tag, |id| {
                    Message::Preview(
                        id,
                        Box::new(move |content| {
                            on_main(move |ui| {
                                let mtm = ui.mtm;
                                let panel = ui.prompts.iter_mut().find(|p| p.prompt.id == id);
                                if let Some(panel) = panel {
                                    panel.preview(mtm, content.as_ref());
                                }
                            });
                        }),
                    )
                });
            });
        }

        #[unsafe(method(countDown:))]
        fn count_down(&self, _timer: &NSTimer) {
            with(|ui| ui.prompts.iter().for_each(PromptPanel::tick));
        }

        #[unsafe(method(clockChanged:))]
        fn clock_changed(&self, _notification: &NSNotification) {
            with(|ui| ui.send(Message::ClockChanged));
        }
    }
);

thread_local! {
    /// The rules in the table. Apart from `UI`, because AppKit asks for them
    /// while `UI` is in use.
    static ROWS: RefCell<Vec<crate::rules::RuleText>> = const { RefCell::new(Vec::new()) };
}

impl Target {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        // SAFETY: `new` of NSObject has this signature.
        unsafe { msg_send![super(Self::alloc(mtm).set_ivars(())), init] }
    }
}
