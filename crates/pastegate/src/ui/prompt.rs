//! The small panel that asks about one copy.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AllocAnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSButton, NSEvent, NSFloatingWindowLevel, NSImage, NSImageScaling,
    NSImageView, NSPanel, NSScreen, NSTextField, NSWindowCollectionBehavior, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_foundation::{NSData, NSObjectProtocol, NSString};
use pastegate_core::Direction;
use pastegate_macos::{Kind, Snapshot};

use super::widgets::{Call, Place, bold, label, rect, small, text};
use crate::clock;
use crate::controller::Prompt;
use crate::rules::kind_word;
use crate::status::size_text;

const WIDTH: f64 = 340.0;
const HEIGHT: f64 = 128.0;
const PREVIEW: f64 = 150.0;
const LONGEST_PREVIEW: usize = 400;
/// The panel can appear or move under a click that was meant for something else.
const TOO_FAST_MS: u64 = 500;

define_class!(
    // SAFETY: the class adds no state and no Drop.
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[name = "PasteGatePromptButton"]
    struct PromptButton;

    // SAFETY: the protocol has no rules of its own.
    unsafe impl NSObjectProtocol for PromptButton {}

    impl PromptButton {
        /// The app is never in front, and the first click has to count.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }
    }
);

/// One prompt on the screen.
pub struct PromptPanel {
    /// The question. The panel never holds the content.
    pub prompt: Prompt,
    /// Goes back from the buttons.
    pub tag: isize,
    /// The window.
    pub panel: Retained<NSPanel>,
    facts: Retained<NSTextField>,
    countdown: Retained<NSTextField>,
    /// When it came to the place where it is now.
    shown_at: u64,
    previewed: bool,
}

impl PromptPanel {
    /// Shows the panel. `place` counts the panels that are already there.
    pub fn new(mtm: MainThreadMarker, target: &AnyObject, prompt: Prompt, tag: isize) -> Self {
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::NonactivatingPanel
            | NSWindowStyleMask::UtilityWindow;
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            rect(0.0, 0.0, WIDTH, HEIGHT),
            style,
            NSBackingStoreType::Buffered,
            false,
        );
        // SAFETY: `Retained` keeps the panel, so AppKit must not free it.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setTitle(&text("PasteGate"));
        panel.setLevel(NSFloatingWindowLevel);
        panel.setHidesOnDeactivate(false);
        panel.setBecomesKeyOnlyIfNeeded(true);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );

        let place = Place { height: HEIGHT };
        let view = panel.contentView().expect("a panel has a view");
        let question = label(
            mtm,
            match prompt.direction {
                Direction::Incoming => "Let this copy in from your other device?",
                Direction::Outgoing => "Send this copy to your other devices?",
            },
            place.at(16.0, 12.0, WIDTH - 32.0, 20.0),
        );
        bold(&question);
        let facts = label(mtm, "", place.at(16.0, 34.0, WIDTH - 32.0, 34.0));
        let countdown = label(mtm, "", place.at(16.0, 70.0, WIDTH - 32.0, 16.0));
        small(&countdown);
        for part in [&question, &facts, &countdown] {
            view.addSubview(part);
        }
        for (title, x, action) in [
            ("Preview", 12.0, sel!(promptPreview:)),
            ("Block", WIDTH - 200.0, sel!(promptBlock:)),
            ("Allow", WIDTH - 102.0, sel!(promptAllow:)),
        ] {
            let frame = place.at(x, 92.0, 90.0, 28.0);
            let button = PromptButton::titled(
                mtm,
                title,
                frame,
                Call {
                    target,
                    action,
                    tag,
                },
            );
            view.addSubview(&button);
        }

        let mut this = Self {
            prompt,
            tag,
            panel,
            facts,
            countdown,
            shown_at: clock::now().mono.0,
            previewed: false,
        };
        this.update(this.prompt.clone());
        this
    }

    /// Shows it at [`PromptPanel::put`] and leaves the focus where it is.
    pub fn show(&mut self, mtm: MainThreadMarker, above: f64) {
        self.put(mtm, above);
        self.panel.orderFrontRegardless();
    }

    /// Puts it below the menu bar at the right, under other prompts that are
    /// `above` points high together. At a new place it takes no click at first,
    /// because that one was meant for what was there before.
    pub fn put(&mut self, mtm: MainThreadMarker, above: f64) {
        if let Some(screen) = NSScreen::mainScreen(mtm) {
            let free = screen.visibleFrame();
            let size = self.panel.frame().size;
            let mut corner = free.origin;
            corner.x += free.size.width - size.width - 12.0;
            corner.y += free.size.height - size.height - 12.0 - above;
            let before = self.panel.frame().origin;
            self.panel.setFrameOrigin(corner);
            if self.panel.frame().origin != before {
                self.shown_at = clock::now().mono.0;
            }
        }
    }

    /// The height it takes from the prompts below it.
    pub fn room(&self) -> f64 {
        self.panel.frame().size.height + 8.0
    }

    /// Shows newer facts.
    pub fn update(&mut self, prompt: Prompt) {
        self.prompt = prompt;
        self.facts
            .setStringValue(&text(&facts_line(&self.prompt, &app_name)));
        self.tick();
    }

    /// Shows the time that is left.
    pub fn tick(&self) {
        let left = clock::until(clock::now().mono, self.prompt.deadline);
        let seconds = left.as_millis().div_ceil(1000);
        self.countdown.setStringValue(&text(&format!(
            "Without an answer it is blocked in {seconds} s."
        )));
    }

    /// Whether a click can be meant for this panel.
    pub fn is_answerable(&self) -> bool {
        clock::now().mono.0 >= self.shown_at + TOO_FAST_MS
    }

    /// Adds the content below the buttons. Only after the user asked for it.
    pub fn preview(&mut self, mtm: MainThreadMarker, content: Option<&Snapshot>) {
        if self.previewed {
            return;
        }
        // Without content it can still come, so the button keeps working.
        self.previewed = content.is_some();
        let view = self.panel.contentView().expect("a panel has a view");
        let frame = self.panel.frame();
        if view.frame().size.height < HEIGHT + PREVIEW {
            let mut larger = frame;
            larger.size.height += PREVIEW;
            larger.origin.y -= PREVIEW;
            for part in view.subviews().iter() {
                let mut moved = part.frame();
                moved.origin.y += PREVIEW;
                part.setFrame(moved);
            }
            self.panel.setFrame_display(larger, true);
        } else if let Some(old) = view.subviews().lastObject() {
            old.removeFromSuperview();
        }
        let area = rect(16.0, 8.0, WIDTH - 32.0, PREVIEW - 8.0);
        let image = content.and_then(image_of);
        if let Some(image) = image {
            let picture = NSImageView::imageViewWithImage(&image, mtm);
            picture.setFrame(area);
            picture.setImageScaling(NSImageScaling::ScaleProportionallyDown);
            view.addSubview(&picture);
        } else {
            let shown = label(mtm, &preview_text(content), area);
            small(&shown);
            view.addSubview(&shown);
        }
    }

    /// Takes it off the screen.
    pub fn close(&self) {
        self.panel.orderOut(None);
    }
}

impl PromptButton {
    fn titled(
        mtm: MainThreadMarker,
        title: &str,
        frame: objc2_foundation::NSRect,
        call: Call,
    ) -> Retained<NSButton> {
        // SAFETY: the class method of NSButton makes an object of the class it
        // is called on, and the target is never freed.
        let this: Retained<Self> = unsafe {
            msg_send![
                <Self as objc2::ClassType>::class(),
                buttonWithTitle: &*text(title),
                target: Some(call.target),
                action: Some(call.action),
            ]
        };
        let _ = mtm;
        this.setFrame(frame);
        this.setTag(call.tag);
        this.into_super()
    }
}

/// `Text, 12 bytes, copied in Notes`.
pub fn facts_line(prompt: &Prompt, name_of: &dyn Fn(&str) -> String) -> String {
    let kind = match prompt.kind.map(kind_word) {
        Some("text") => "Text",
        Some("link") => "Link",
        Some("image") => "Image",
        Some("file") => "File",
        _ => "Other content",
    };
    let size = prompt
        .size
        .map_or_else(|| "size not known yet".to_owned(), size_text);
    match (&prompt.app, prompt.direction) {
        (Some(app), _) => format!("{kind}, {size}, copied in {}", name_of(app.as_str())),
        (None, Direction::Outgoing) => format!("{kind}, {size}, from an unknown app"),
        (None, Direction::Incoming) => format!("{kind}, {size}"),
    }
}

/// The name in the Finder, or the bundle id when no app has it.
fn app_name(bundle_id: &str) -> String {
    NSWorkspace::sharedWorkspace()
        .URLForApplicationWithBundleIdentifier(&text(bundle_id))
        .and_then(|url| url.lastPathComponent())
        .map_or_else(
            || bundle_id.to_owned(),
            |name| name.to_string().trim_end_matches(".app").to_owned(),
        )
}

fn image_of(content: &Snapshot) -> Option<Retained<NSImage>> {
    if content.kind() != Kind::Image {
        return None;
    }
    let data = content.items().iter().find_map(|item| {
        ["public.png", "public.jpeg", "public.heic", "public.tiff"]
            .into_iter()
            .find_map(|name| item.data(name))
    })?;
    NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(data))
}

fn preview_text(content: Option<&Snapshot>) -> String {
    let Some(content) = content else {
        return "The content is not here yet. Try again in a moment.".to_owned();
    };
    let files: Vec<String> = content
        .items()
        .iter()
        .filter_map(|item| item.data("public.file-url"))
        .filter_map(|url| {
            let url = NSString::from_str(std::str::from_utf8(url).ok()?);
            let path = objc2_foundation::NSURL::URLWithString(&url)?;
            Some(path.lastPathComponent()?.to_string())
        })
        .collect();
    let mut shown = if files.is_empty() {
        content.text().unwrap_or_default().to_owned()
    } else {
        files.join("\n")
    };
    if shown.is_empty() {
        return "There is no preview for this kind of content.".to_owned();
    }
    if let Some((end, _)) = shown.char_indices().nth(LONGEST_PREVIEW) {
        shown.truncate(end);
        shown.push('…');
    }
    shown
}
