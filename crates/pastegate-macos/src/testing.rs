//! Private clipboards and settings domains, so no test touches the real ones.

use std::fs::File;
use std::ops::Deref;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardItemDataProvider};
use objc2_core_foundation::{
    CFBoolean, CFNumber, CFPreferencesSetValue, CFPreferencesSynchronize, CFString, CFType,
    kCFPreferencesAnyHost, kCFPreferencesCurrentHost, kCFPreferencesCurrentUser,
};
use objc2_foundation::{NSArray, NSData, NSObject, NSObjectProtocol, NSString};

use crate::{Access, Clipboard, Gates, Item, Snapshot};

fn unique_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let process = std::process::id();
    format!("io.github.geiserx.pastegate.test.{process}.{number}")
}

pub fn text(content: &str) -> Snapshot {
    Snapshot::new(vec![Item::new().with("public.utf8-plain-text", content)])
}

/// Gates that control nothing. All tests share two settings domains, and a lock
/// file lets one test at a time use them. macOS writes a file for each domain
/// some time after the last change, so a domain per test would leave many files.
pub struct TestGates {
    gates: Gates,
    _turn: File,
}

const DOMAINS: [&str; 2] = [
    "io.github.geiserx.pastegate.test.gates",
    "io.github.geiserx.pastegate.test.journal",
];

impl TestGates {
    pub fn new() -> Self {
        let turn = File::create(std::env::temp_dir().join("pastegate-test.lock")).unwrap();
        turn.lock().unwrap();
        // An earlier run can have stopped halfway.
        clear();
        Self {
            gates: Gates::with_domains(DOMAINS[0], DOMAINS[1]),
            _turn: turn,
        }
    }

    pub fn set_for_this_host(&self, key: &str, value: Option<i64>) {
        let value = value.map(CFNumber::new_i64);
        set(DOMAINS[0], key, value.as_deref().map(|v| &**v), true);
    }

    pub fn switch_sharing_off(&self) {
        let off = CFBoolean::new(false);
        set(DOMAINS[0], "ClipboardSharingEnabled", Some(off), false);
    }
}

fn set(domain: &str, key: &str, value: Option<&CFType>, this_host: bool) {
    // SAFETY: constants that CoreFoundation sets up when it loads.
    let (user, any, this) = unsafe {
        (
            kCFPreferencesCurrentUser,
            kCFPreferencesAnyHost,
            kCFPreferencesCurrentHost,
        )
    };
    let host = if this_host { this } else { any };
    let domain = CFString::from_str(domain);
    // SAFETY: the value is a number or a boolean, so it is a property list.
    unsafe { CFPreferencesSetValue(&CFString::from_str(key), value, &domain, user, host) };
    assert!(CFPreferencesSynchronize(&domain, user, host));
}

impl Deref for TestGates {
    type Target = Gates;

    fn deref(&self) -> &Gates {
        &self.gates
    }
}

impl Drop for TestGates {
    fn drop(&mut self) {
        clear();
    }
}

fn clear() {
    for domain in DOMAINS {
        for key in [
            "ClipboardSharingEnabled",
            "UASharedPboardLocalAdvertisementTime",
            "UASharedPboardRemoteAvailableTimeout",
        ] {
            set(domain, key, None, false);
            set(domain, key, None, true);
        }
    }
}

/// A private clipboard that is released at the end.
pub struct TestClipboard(Clipboard);

impl TestClipboard {
    pub fn new() -> Self {
        Self(Clipboard::named(&unique_name()))
    }

    /// The same clipboard, seen by an app that knows nothing about our writes.
    pub fn other_app(&self) -> Clipboard {
        let name = self.0.pasteboard().name().to_string();
        Clipboard::named(&name)
    }

    pub fn set_access(&mut self, access: Access) {
        self.0.access_for_test = Some(access);
    }

    /// macOS makes every write wait, as it does during a download.
    pub fn delay_writes(&mut self, delay: Duration) {
        self.0.write_delay_for_test = delay;
    }

    /// macOS clears the clipboard for a write, and then refuses the content.
    pub fn refuse_writes(&mut self, refuse: bool) {
        self.0.refuse_writes_for_test = refuse;
    }

    /// Every write waits between clearing the clipboard and filling it.
    pub fn pause_inside_writes(&mut self, pause: Duration) {
        self.0.write_gap_for_test = pause;
    }

    /// Shares wait this long after the last copy. Without this call they do not
    /// wait.
    pub fn quiet_time(&mut self, quiet: Duration) {
        self.0.quiet_for_test = quiet;
    }

    /// Another app copies text that takes `delay` to arrive.
    pub fn offer_slowly(&self, more_types: &[&str], delay: Duration) {
        let item = NSPasteboardItem::new();
        let name = NSString::from_str("public.utf8-plain-text");
        let provider = SlowProvider::new(delay);
        assert!(item.setDataProvider_forTypes(
            ProtocolObject::from_ref(&*provider),
            &NSArray::from_retained_slice(&[name]),
        ));
        for name in more_types {
            assert!(item.setData_forType(&NSData::new(), &NSString::from_str(name)));
        }
        let pasteboard = self.0.pasteboard();
        pasteboard.clearContents();
        let items = NSArray::from_retained_slice(&[ProtocolObject::from_retained(item)]);
        assert!(pasteboard.writeObjects(&items));
    }
}

impl Deref for TestClipboard {
    type Target = Clipboard;

    fn deref(&self) -> &Clipboard {
        &self.0
    }
}

impl Drop for TestClipboard {
    fn drop(&mut self) {
        // SAFETY: the method takes nothing and returns nothing.
        let () = unsafe { msg_send![&*self.0.pasteboard(), releaseGlobally] };
    }
}

define_class!(
    // SAFETY: NSObject has no rules for subclasses, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[name = "PasteGateSlowProvider"]
    #[ivars = Duration]
    struct SlowProvider;

    // SAFETY: NSObjectProtocol has no rules of its own.
    unsafe impl NSObjectProtocol for SlowProvider {}

    // SAFETY: the method has the signature that the protocol declares.
    unsafe impl NSPasteboardItemDataProvider for SlowProvider {
        #[unsafe(method(pasteboard:item:provideDataForType:))]
        fn provide(
            &self,
            _pasteboard: Option<&NSPasteboard>,
            item: &NSPasteboardItem,
            name: &NSString,
        ) {
            thread::sleep(*self.ivars());
            item.setData_forType(&NSData::with_bytes(b"slow"), name);
        }
    }
);

impl SlowProvider {
    fn new(delay: Duration) -> Retained<Self> {
        let this = Self::alloc().set_ivars(delay);
        // SAFETY: `init` of NSObject has this signature.
        unsafe { msg_send![super(this), init] }
    }
}
