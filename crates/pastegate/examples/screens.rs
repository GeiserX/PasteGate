//! Draws the real menu, prompt, settings window and icons with made-up data and
//! saves them as PNG files. It touches neither the clipboard nor the gates, and
//! it needs no permission, because it takes pictures of its own windows only.
//!
//! ```text
//! cargo run -p pastegate --example screens -- FOLDER [light]
//! ```

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    mac::main();
}

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSImageView,
        NSMenu, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{
        NSArray, NSData, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect, NSRunLoop,
        NSRunLoopCommonModes, NSSize, NSString, NSTimer,
    };
    use pastegate::controller::{Prompt, Settings, ValidSettings};
    use pastegate::rules::{Loaded, load};
    use pastegate::status::{Look, Side, State, Status, Wait, Waiting};
    use pastegate::{clock, paths::Paths, ui};
    use pastegate_core::{
        AppId, Config, Direction, Effect, Engine, Event, Item, ItemId, Kind, Marking, Mono,
        PerDirection, Policy,
    };
    use pastegate_macos as macos;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        /// The rectangle, the options, the window and the image options.
        fn CGWindowListCreateImage(
            bounds: NSRect,
            list: u32,
            window: u32,
            image: u32,
        ) -> *mut AnyObject;
        fn CGWindowListCopyWindowInfo(list: u32, window: u32) -> *mut AnyObject;
    }

    const CONFIG: &str = r#"
incoming = "always"
outgoing = "ask"
ask_timeout_seconds = 30
[[rules]]
direction = "outgoing"
app = "com.example.bank"
policy = "never"
[[rules]]
direction = "outgoing"
kind = "text"
max_bytes = 100000
pattern = '^\d{6}$'
policy = "never"
[[rules]]
kind = "image"
min_bytes = 5000000
policy = "manual"
"#;

    thread_local! {
        static STEP: Cell<usize> = const { Cell::new(0) };
        static FOLDER: RefCell<PathBuf> = RefCell::new(PathBuf::new());
        static NAME: Cell<&'static str> = const { Cell::new("dark") };
    }

    define_class!(
        // SAFETY: NSObject has no rules for subclasses, and there is no Drop.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "PasteGateScreens"]
        struct Director;

        // SAFETY: the protocol has no rules of its own.
        unsafe impl NSObjectProtocol for Director {}

        impl Director {
            #[unsafe(method(next:))]
            fn next(&self, _timer: &NSTimer) {
                step(self.mtm());
            }

            #[unsafe(method(openMenu:))]
            fn open_menu(&self, _nothing: Option<&AnyObject>) {
                let menu = NEXT_MENU.take().expect("set before");
                menu.popUpMenuPositioningItem_atLocation_inView(
                    None,
                    NSPoint::new(300.0, 900.0),
                    None,
                );
            }
        }
    );

    pub fn main() {
        let mtm = MainThreadMarker::new().expect("the main thread");
        let folder = PathBuf::from(std::env::args().nth(1).expect("a folder"));
        std::fs::create_dir_all(&folder).expect("the folder");
        let light = std::env::args().nth(2).as_deref() == Some("light");
        if light {
            NAME.set("light");
        }
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        set_appearance(&app, light);
        let config = folder.join("config.toml");
        std::fs::write(&config, CONFIG).expect("the file");
        FOLDER.set(folder.clone());
        ui::install(mtm, Paths::in_folder(folder), false);
        let settings = settings(load(&config).expect("a valid file"));
        ui::with(|ui| ui.show(status(), &settings));

        // SAFETY: `new` of NSObject has this signature.
        let director: Retained<Director> = unsafe { msg_send![Director::class_(), new] };
        // SAFETY: the director lives until the process ends and has the action.
        let timer = unsafe {
            NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                1.0,
                &director,
                sel!(next:),
                None,
                true,
            )
        };
        // SAFETY: a constant that Foundation sets up when it loads.
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
        DIRECTOR.set(Some(director));
        app.run();
    }

    thread_local! {
        static DIRECTOR: RefCell<Option<Retained<Director>>> = const { RefCell::new(None) };
    }

    impl Director {
        fn class_() -> &'static AnyClass {
            <Self as objc2::ClassType>::class()
        }
    }

    fn set_appearance(app: &NSApplication, light: bool) {
        let name = if light {
            "NSAppearanceNameAqua"
        } else {
            "NSAppearanceNameDarkAqua"
        };
        // SAFETY: both methods have these signatures.
        unsafe {
            let look: Option<Retained<AnyObject>> =
                msg_send![class!(NSAppearance), appearanceNamed: &*NSString::from_str(name)];
            let () = msg_send![app, setAppearance: look.as_deref()];
        }
    }

    /// One picture a second. The menu runs its own loop while it is open.
    fn step(mtm: MainThreadMarker) {
        let step = STEP.get();
        STEP.set(step + 1);
        match step {
            0 => {
                let ids = two_ids();
                ui::with(|ui| {
                    ui.prompt(prompt(ids[0], Direction::Outgoing));
                    ui.prompt(prompt(ids[1], Direction::Incoming));
                });
            }
            1 => {
                ui::with(|ui| {
                    save(&ui.prompts[0].panel, "prompt");
                    let text = macos::Snapshot::new(vec![
                        macos::Item::new()
                            .with("public.utf8-plain-text", "PasteGate test\nsecond line"),
                    ]);
                    ui.prompts[1].preview(mtm, Some(&text));
                });
            }
            2 => {
                ui::with(|ui| {
                    save(&ui.prompts[1].panel, "prompt-preview");
                    for panel in &ui.prompts {
                        let focus = panel.panel.isKeyWindow();
                        println!("prompt has the focus: {focus}");
                    }
                    let (first, second) = (ui.prompts[0].prompt.id, ui.prompts[1].prompt.id);
                    let top = |ui: &ui::Ui| {
                        let frame = ui.prompts.last().expect("a prompt").panel.frame();
                        frame.origin.y + frame.size.height
                    };
                    let before = top(ui);
                    ui.close_prompt(first);
                    println!("the second prompt moved up: {}", top(ui) > before);
                    // It was there for two seconds, but not at this place.
                    let is_answerable = ui.prompts[0].is_answerable();
                    println!("a click right after that counts: {is_answerable}");
                    std::thread::sleep(std::time::Duration::from_millis(600));
                    let is_answerable = ui.prompts[0].is_answerable();
                    println!("a click 0.6 s later counts: {is_answerable}");
                    ui.close_prompt(second);
                    let app = NSApplication::sharedApplication(mtm);
                    println!("app is active: {}", app.isActive());
                    ui.open_settings();
                });
                ui::with(|ui| ui.window.as_ref().map(|window| window.select(1)));
            }
            3 => {
                ui::with(|ui| {
                    let window = ui.window.as_mut().expect("open");
                    save(&window.window, "settings");
                    let mut broken = window.settings.clone();
                    broken.error = Some("line 3: unknown variant `sometimes`".to_owned());
                    window.show(&broken);
                });
            }
            4 => {
                ui::with(|ui| {
                    let window = ui.window.as_ref().expect("open");
                    save(&window.window, "settings-error");
                    window.window.close();
                });
                icons(mtm);
            }
            5 => {
                ICONS.with_borrow(|window| save(window.as_ref().expect("made"), "icons"));
                let menu = ui::with(|ui| ui.menu.clone());
                open_soon(menu.expect("installed"));
            }
            6 => {
                save_menu("menu");
                let menu = ui::with(|ui| ui.menu.clone()).expect("installed");
                menu.cancelTracking();
                // A submenu is a menu of its own.
                open_soon(submenu(&menu).expect("a submenu"));
            }
            7 => {
                save_menu("submenu");
                std::process::exit(0);
            }
            _ => {}
        }
    }

    thread_local! {
        static ICONS: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
        static NEXT_MENU: RefCell<Option<Retained<NSMenu>>> = const { RefCell::new(None) };
    }

    /// Later, because the timer waits for the end of its call, and an open menu
    /// would never let it end.
    fn open_soon(menu: Retained<NSMenu>) {
        NEXT_MENU.set(Some(menu));
        DIRECTOR.with_borrow(|director| {
            // SAFETY: the method takes one object, or none.
            let () = unsafe {
                msg_send![
                    &**director.as_ref().expect("made"),
                    performSelector: sel!(openMenu:),
                    withObject: None::<&AnyObject>,
                    afterDelay: 0.1f64,
                    inModes: &*NSArray::from_slice(&[objc2_foundation::NSDefaultRunLoopMode]),
                ]
            };
        });
    }

    fn submenu(menu: &NSMenu) -> Option<Retained<NSMenu>> {
        (0..menu.numberOfItems()).find_map(|place| menu.itemAtIndex(place)?.submenu())
    }

    fn icons(mtm: MainThreadMarker) {
        let looks = [
            Look::Open,
            Look::Closed,
            Look::Waiting,
            Look::Paused,
            Look::Error,
        ];
        let size = NSRect::new(NSPoint::new(100.0, 100.0), NSSize::new(300.0, 80.0));
        // SAFETY: the window is never closed, so it is never released.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                size,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
        let view = window.contentView().expect("a view");
        for (place, look) in looks.into_iter().enumerate() {
            let (symbol, words) = ui::menu::icon(look);
            let image = ui::icon_image(symbol, words).expect("macOS has the symbol");
            let shown = NSImageView::imageViewWithImage(&image, mtm);
            #[expect(clippy::cast_precision_loss, reason = "five places")]
            let x = 20.0 + 54.0 * place as f64;
            shown.setFrame(NSRect::new(NSPoint::new(x, 20.0), NSSize::new(40.0, 40.0)));
            view.addSubview(&shown);
        }
        window.orderFrontRegardless();
        ICONS.set(Some(window));
    }

    fn save(window: &NSWindow, what: &str) {
        window.displayIfNeeded();
        save_number(
            u32::try_from(window.windowNumber()).expect("on screen"),
            what,
        );
    }

    /// The menu is the only window of this process that is on a menu level.
    fn save_menu(what: &str) {
        // SAFETY: the function gives an array of dictionaries that we own.
        let all: Retained<NSArray<AnyObject>> =
            unsafe { Retained::from_raw(CGWindowListCopyWindowInfo(1, 0).cast()).expect("a list") };
        let number = |window: &AnyObject, key: &str| -> i64 {
            // SAFETY: the dictionary has numbers under these keys.
            let value: Option<Retained<NSNumber>> =
                unsafe { msg_send![window, objectForKey: &*NSString::from_str(key)] };
            value.map_or(-1, |value| value.as_i64())
        };
        let found = all.iter().find(|window| {
            number(window, "kCGWindowOwnerPID") == i64::from(std::process::id())
                && number(window, "kCGWindowLayer") == 101
        });
        match found {
            Some(window) => save_number(
                u32::try_from(number(&window, "kCGWindowNumber")).expect("a number"),
                what,
            ),
            None => println!("no menu window of this process"),
        }
    }

    fn save_number(window: u32, what: &str) {
        // An empty rectangle at infinity means the bounds of the window.
        let bounds = NSRect::new(
            NSPoint::new(f64::INFINITY, f64::INFINITY),
            NSSize::new(0.0, 0.0),
        );
        // SAFETY: plain numbers. The image is ours to release. The class has
        // these two methods.
        let png: Option<Retained<NSData>> = unsafe {
            let image = Retained::from_raw(CGWindowListCreateImage(bounds, 8, window, 1));
            let Some(image) = image else {
                return println!("{what}: macOS gave no picture");
            };
            let made: *mut AnyObject = msg_send![class!(NSBitmapImageRep), alloc];
            // `msg_send!` refuses to pass a CGImage as an object, so this is the
            // plain call that it would make.
            let rep: Option<Retained<AnyObject>> = {
                let raw: *mut AnyObject = {
                    let send: unsafe extern "C" fn(
                        *mut AnyObject,
                        objc2::runtime::Sel,
                        *const AnyObject,
                    ) -> *mut AnyObject = std::mem::transmute(
                        objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn(),
                    );
                    send(made, sel!(initWithCGImage:), Retained::as_ptr(&image))
                };
                Retained::from_raw(raw)
            };
            let empty = objc2_foundation::NSDictionary::<NSString, AnyObject>::new();
            rep.and_then(
                |rep| msg_send![&*rep, representationUsingType: 4usize, properties: &*empty],
            )
        };
        let path = FOLDER.with_borrow(|folder| folder.join(format!("{what}-{}.png", NAME.get())));
        std::fs::write(&path, png.expect("a PNG").to_vec()).expect("the file");
        println!("{}", path.display());
    }

    fn settings(loaded: Loaded) -> Settings {
        Settings {
            valid: Some(ValidSettings {
                defaults: PerDirection {
                    incoming: Policy::Always,
                    outgoing: Policy::Ask,
                },
                ask_timeout: 30,
                delay: 10,
                allow_concealed: false,
                rules: loaded.rules,
            }),
            error: None,
        }
    }

    fn status() -> Status {
        Status {
            state: State::Running,
            universal_clipboard: true,
            incoming: Side {
                policy: Some("always".to_owned()),
                window_ends_ms: Some(clock::now().wall.0 + 9 * 60_000),
                can_cross: true,
                unprotected: false,
                waiting: None,
            },
            outgoing: Side {
                policy: Some("manual".to_owned()),
                window_ends_ms: None,
                can_cross: true,
                unprotected: false,
                waiting: Some(Waiting {
                    copy: 1,
                    wait: Wait::Command,
                    kind: "text".to_owned(),
                    bytes: Some(1234),
                    seconds_left: None,
                }),
            },
            problems: vec![
                "The configuration file is not valid: line 3: unknown variant `sometimes`"
                    .to_owned(),
            ],
            notice: None,
        }
    }

    fn prompt(id: ItemId, direction: Direction) -> Prompt {
        Prompt {
            id,
            direction,
            kind: Some(Kind::Text),
            size: Some(1234),
            app: (direction == Direction::Outgoing).then(|| AppId::new("com.apple.Notes")),
            deadline: Mono(clock::now().mono.0 + 30_000),
        }
    }

    /// Only an engine makes ids.
    fn two_ids() -> [ItemId; 2] {
        let config: Config = "incoming = \"ask\"\noutgoing = \"ask\""
            .parse()
            .expect("valid");
        let now = clock::now();
        let windows = PerDirection::default();
        let (mut engine, _) = Engine::start(Ok(config), windows, now, clock::boot());
        Direction::ALL.map(|direction| {
            let item = Item {
                marking: Marking::Unmarked,
                ..Item::default()
            };
            engine
                .handle(now, Event::Copied { direction, item })
                .into_iter()
                .find_map(|effect| match effect {
                    Effect::Hold { id, .. } => Some(id),
                    _ => None,
                })
                .expect("ask holds")
        })
    }
}
