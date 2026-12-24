//! Small helpers for controls at fixed places.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSButton, NSColor, NSFont, NSPopUpButton, NSTextField};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

/// Where controls go: measured from the top, as one reads.
#[derive(Clone, Copy)]
pub struct Place {
    /// The height of the view.
    pub height: f64,
}

impl Place {
    /// The frame for AppKit, which measures from the bottom.
    pub fn at(self, x: f64, top: f64, width: f64, height: f64) -> NSRect {
        rect(x, self.height - top - height, width, height)
    }
}

pub fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

pub fn text(text: &str) -> Retained<NSString> {
    NSString::from_str(text)
}

pub fn label(mtm: MainThreadMarker, title: &str, frame: NSRect) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&text(title), mtm);
    label.setFrame(frame);
    label.setSelectable(false);
    label
}

pub fn small(label: &NSTextField) {
    label.setFont(Some(&NSFont::systemFontOfSize(11.0)));
    label.setTextColor(Some(&NSColor::secondaryLabelColor()));
}

pub fn bold(label: &NSTextField) {
    label.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
}

/// What a control calls. The target must live as long as the control.
#[derive(Clone, Copy)]
pub struct Call<'a> {
    pub target: &'a AnyObject,
    pub action: Sel,
    pub tag: isize,
}

impl Call<'_> {
    fn connect(self, control: &objc2_app_kit::NSControl) {
        control.setTag(self.tag);
        // SAFETY: the target is the one app-wide object, which is never freed,
        // and it has the action.
        unsafe {
            control.setTarget(Some(self.target));
            control.setAction(Some(self.action));
        }
    }
}

pub fn field(mtm: MainThreadMarker, frame: NSRect, call: Option<Call>) -> Retained<NSTextField> {
    let field = NSTextField::initWithFrame(NSTextField::alloc(mtm), frame);
    if let Some(call) = call {
        call.connect(&field);
    }
    field
}

pub fn button(mtm: MainThreadMarker, title: &str, frame: NSRect, call: Call) -> Retained<NSButton> {
    // SAFETY: without a target there is nothing to get wrong. `connect` sets it.
    let button = unsafe { NSButton::buttonWithTitle_target_action(&text(title), None, None, mtm) };
    button.setFrame(frame);
    call.connect(&button);
    button
}

pub fn checkbox(
    mtm: MainThreadMarker,
    title: &str,
    frame: NSRect,
    call: Call,
) -> Retained<NSButton> {
    // SAFETY: as in `button`.
    let button =
        unsafe { NSButton::checkboxWithTitle_target_action(&text(title), None, None, mtm) };
    button.setFrame(frame);
    call.connect(&button);
    button
}

pub fn popup<'a>(
    mtm: MainThreadMarker,
    titles: impl IntoIterator<Item = &'a str>,
    frame: NSRect,
    call: Option<Call>,
) -> Retained<NSPopUpButton> {
    let popup = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), frame, false);
    for title in titles {
        popup.addItemWithTitle(&text(title));
    }
    if let Some(call) = call {
        call.connect(&popup);
    }
    popup
}

/// The place of the chosen title.
pub fn chosen(popup: &NSPopUpButton) -> usize {
    usize::try_from(popup.indexOfSelectedItem()).unwrap_or(0)
}

pub fn choose(popup: &NSPopUpButton, place: usize) {
    popup.selectItemAtIndex(isize::try_from(place).unwrap_or(0));
}
