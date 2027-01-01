//! The host's input method in the guest's apps, through the text input protocol (version 3) of
//! those that speak it. Smithay's own takes text only from an input method inside the guest,
//! and there is none: the host's is used.
//!
//! An app that does not speak the protocol (an X11 app, or an old one) is typed to: what the
//! host's input method composes and commits goes to it as presses of keys that no keyboard has. A
//! syllable that changes while it is composed is deleted and typed anew, so the user sees it grow.

use dsx_guest_windows::types::envelope::Body;
use dsx_protocol::control::{
    ImeCommit, ImeComposition, ImeCursor, ImeDeleteSurrounding, ImeEditor, ImeInputKind,
};
use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::{
    zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
    zwp_text_input_v3::{self, ChangeCause, ContentHint, ContentPurpose, ZwpTextInputV3},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};
use smithay::utils::{Logical, Rectangle};

use super::State;
use crate::keymap::typed;
use crate::text::{byte_of, retyped, Surrounding};

/// The key that deletes the character before the cursor, as evdev numbers it.
const BACKSPACE: u32 = 14;

/// How high a line of text is taken to be, in units, in an app that does not say.
const LINE: f64 = 20.0;

/// What an app says of its text field, all at once with its commit.
#[derive(Debug, Clone, Default)]
struct Field {
    enabled: bool,
    around: Option<Surrounding>,
    kind: ImeInputKind,
    cursor: Option<Rectangle<i32, Logical>>,
}

struct TextInput {
    object: ZwpTextInputV3,
    /// How often the app committed: an answer names the state it is for.
    commits: u32,
    pending: Field,
    now: Field,
    /// A composition is shown in the field.
    composing: bool,
}

#[derive(Default)]
pub struct TextInputs {
    inputs: Vec<TextInput>,
    focus: Option<WlSurface>,
    /// What the host was last told, so it hears only what is new.
    told: Option<ImeEditor>,
    told_cursor: Option<ImeCursor>,
    /// What was typed of a composition that goes on, in an app that takes only keys.
    composed: String,
}

pub fn global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<State, ZwpTextInputManagerV3, ()>(1, ())
}

fn kind(hint: WEnum<ContentHint>, purpose: WEnum<ContentPurpose>) -> ImeInputKind {
    let hidden = matches!(hint, WEnum::Value(hint)
        if hint.intersects(ContentHint::HiddenText | ContentHint::SensitiveData));
    match purpose {
        WEnum::Value(ContentPurpose::Pin) => ImeInputKind::NumberPassword,
        WEnum::Value(ContentPurpose::Password) => ImeInputKind::Password,
        _ if hidden => ImeInputKind::Password,
        WEnum::Value(ContentPurpose::Digits | ContentPurpose::Number) => ImeInputKind::Number,
        WEnum::Value(ContentPurpose::Phone) => ImeInputKind::Phone,
        WEnum::Value(ContentPurpose::Url) => ImeInputKind::Url,
        WEnum::Value(ContentPurpose::Email) => ImeInputKind::Email,
        WEnum::Value(ContentPurpose::Name) => ImeInputKind::PersonName,
        // A terminal takes text as any field does; what it is typed is the app's matter.
        _ => ImeInputKind::Text,
    }
}

impl State {
    fn text_of_focus(&mut self) -> Option<&mut TextInput> {
        let focus = self.text.focus.clone()?;
        self.text
            .inputs
            .iter_mut()
            .find(|input| input.object.id().same_client_as(&focus.id()))
    }

    /// The keys go to another surface.
    pub fn text_focus(&mut self, surface: Option<WlSurface>) {
        if self.text.focus == surface {
            return;
        }
        if let Some(old) = self.text.focus.take().filter(|old| old.is_alive()) {
            for input in &mut self.text.inputs {
                if input.object.id().same_client_as(&old.id()) {
                    input.object.leave(&old);
                    input.now = Field::default();
                    input.pending = Field::default();
                    input.composing = false;
                }
            }
        }
        if let Some(new) = &surface {
            for input in &self.text.inputs {
                if input.object.id().same_client_as(&new.id()) {
                    input.object.enter(new);
                }
            }
        }
        self.text.focus = surface;
        self.text.composed.clear();
        self.text.told = None;
        self.text.told_cursor = None;
        self.tell_field();
    }

    /// Tells the host what field has the focus and what is in it.
    pub(super) fn tell_field(&mut self) {
        let Some(id) = self.input.focus else {
            return;
        };
        let mut editor = ImeEditor {
            task_id: id,
            kind: ImeInputKind::None as i32,
            ..Default::default()
        };
        let mut cursor = None;
        let mut says_no_place = false;
        let focused = self.text.focus.is_some();
        match self.text_of_focus() {
            // It cannot say whether it takes text, so the host's input method may be used in
            // it at any time.
            None if focused => {
                editor.kind = ImeInputKind::Text as i32;
                says_no_place = true;
            }
            None => {}
            Some(input) if input.now.enabled => {
                editor.kind = input.now.kind as i32;
                if let Some(around) = &input.now.around {
                    (editor.selection_start, editor.selection_end) = around.selection();
                    editor.text = around.text.clone();
                }
                cursor = input.now.cursor;
            }
            Some(_) => {}
        }
        if self.text.told.as_ref() != Some(&editor) {
            self.text.told = Some(editor.clone());
            self.tell(Body::ImeEditor(editor));
        }
        if says_no_place {
            // Where the user pressed last is the best that is known of where the text goes.
            if let (Some((x, y)), Some(window)) = (self.pressed_at(id), self.windows.get(&id)) {
                let half = LINE / 2.0 * window.scale;
                let at = super::windows::rect(
                    x as i32,
                    (y - half) as i32,
                    x as i32 + 1,
                    (y + half) as i32,
                );
                self.tell_place(ImeCursor {
                    task_id: id,
                    cursor: Some(at),
                });
            }
            return;
        }
        let Some(cursor) = cursor else { return };
        let Some((place, scale)) = self.place_of_focus(id) else {
            return;
        };
        let pixels = |units: i32| (f64::from(units) * scale).round() as i32;
        let left = cursor.loc.x + place.0;
        let top = cursor.loc.y + place.1;
        let told = ImeCursor {
            task_id: id,
            cursor: Some(super::windows::rect(
                pixels(left),
                pixels(top),
                pixels(left + cursor.size.w),
                pixels(top + cursor.size.h),
            )),
        };
        self.tell_place(told);
    }

    fn tell_place(&mut self, told: ImeCursor) {
        if self.text.told_cursor.as_ref() != Some(&told) {
            self.text.told_cursor = Some(told);
            self.tell(Body::ImeCursor(told));
        }
    }

    /// Where the surface with the keys is in the host's window `id`, in units, and the scale.
    fn place_of_focus(&self, id: i32) -> Option<((i32, i32), f64)> {
        let scale = self.windows.get(&id)?.scale;
        let focus = self.text.focus.as_ref()?;
        let mut place = (0, 0);
        let mut at = self.window_of(focus)?;
        // A menu's field is placed from the window the menu is of.
        while at != id {
            let window = self.windows.get(&at)?;
            let super::windows::Role::Popup(popup) = &window.role else {
                break;
            };
            let loc = popup.with_pending_state(|state| state.geometry.loc);
            place = (place.0 + loc.x, place.1 + loc.y);
            at = window.parent;
        }
        // From the corner of what the host shows of the window.
        let own = self.geometry(self.window_of(focus)?)?.loc + self.around(id);
        Some(((place.0 - own.x, place.1 - own.y), scale))
    }

    pub fn ime_composition(&mut self, composition: ImeComposition) {
        let Some(input) = self.text_of_focus() else {
            if self.text.focus.is_some() {
                self.retype(&composition.text);
                self.text.composed = composition.text;
            }
            return;
        };
        if !input.now.enabled {
            return;
        }
        if composition.text.is_empty() {
            if std::mem::take(&mut input.composing) {
                input.object.preedit_string(None, 0, 0);
                input.object.done(input.commits);
            }
            return;
        }
        let cursor = byte_of(&composition.text, composition.cursor) as i32;
        input
            .object
            .preedit_string(Some(composition.text), cursor, cursor);
        input.object.done(input.commits);
        input.composing = true;
    }

    pub fn ime_commit(&mut self, commit: ImeCommit) {
        if let Some(input) = self.text_of_focus().filter(|input| input.now.enabled) {
            input.composing = false;
            // What was composed goes with the same answer.
            input.object.commit_string(Some(commit.text));
            input.object.done(input.commits);
            return;
        }
        self.retype(&commit.text);
        self.text.composed.clear();
    }

    /// Has the app show `text` where it has what was typed of the composition so far.
    fn retype(&mut self, text: &str) {
        let shown = std::mem::take(&mut self.text.composed);
        let (gone, new) = retyped(&shown, text);
        for _ in 0..gone {
            self.press(BACKSPACE, true);
            self.press(BACKSPACE, false);
        }
        for part in typed(new) {
            if !part.spare.is_empty() {
                self.use_keymap(&part.spare);
            }
            for key in part.keys {
                self.press(key, true);
                self.press(key, false);
            }
        }
    }

    pub fn ime_delete(&mut self, deletion: ImeDeleteSurrounding) {
        let Some(input) = self.text_of_focus().filter(|input| input.now.enabled) else {
            return;
        };
        let around = input.now.around.clone().unwrap_or_default();
        let (before, after) = around.deletion(deletion.before_length, deletion.after_length);
        if before + after > 0 {
            input.object.delete_surrounding_text(before, after);
            input.object.done(input.commits);
        }
    }
}

impl GlobalDispatch<ZwpTextInputManagerV3, ()> for State {
    fn bind(
        _: &mut State,
        _: &DisplayHandle,
        _: &Client,
        manager: New<ZwpTextInputManagerV3>,
        _: &(),
        init: &mut DataInit<'_, State>,
    ) {
        init.init(manager, ());
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for State {
    fn request(
        state: &mut State,
        _: &Client,
        _: &ZwpTextInputManagerV3,
        request: zwp_text_input_manager_v3::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, State>,
    ) {
        if let zwp_text_input_manager_v3::Request::GetTextInput { id, .. } = request {
            let object = init.init(id, ());
            if let Some(focus) = &state.text.focus {
                if object.id().same_client_as(&focus.id()) {
                    object.enter(focus);
                }
            }
            state.text.inputs.push(TextInput {
                object,
                commits: 0,
                pending: Field::default(),
                now: Field::default(),
                composing: false,
            });
            state.tell_field();
        }
    }
}

impl Dispatch<ZwpTextInputV3, ()> for State {
    fn request(
        state: &mut State,
        _: &Client,
        object: &ZwpTextInputV3,
        request: zwp_text_input_v3::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        let Some(input) = state
            .text
            .inputs
            .iter_mut()
            .find(|input| input.object == *object)
        else {
            return;
        };
        match request {
            zwp_text_input_v3::Request::Enable => {
                input.pending = Field {
                    enabled: true,
                    kind: ImeInputKind::Text,
                    ..Field::default()
                }
            }
            zwp_text_input_v3::Request::Disable => input.pending = Field::default(),
            zwp_text_input_v3::Request::SetSurroundingText {
                text,
                cursor,
                anchor,
            } => {
                input.pending.around = Some(Surrounding {
                    text,
                    cursor: cursor.max(0) as usize,
                    anchor: anchor.max(0) as usize,
                })
            }
            zwp_text_input_v3::Request::SetTextChangeCause { cause } => {
                // The text changed under a composition by the app's own doing: it is over.
                if cause == WEnum::Value(ChangeCause::Other) && input.composing {
                    input.composing = false;
                }
            }
            zwp_text_input_v3::Request::SetContentType { hint, purpose } => {
                input.pending.kind = kind(hint, purpose)
            }
            zwp_text_input_v3::Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => {
                input.pending.cursor = Some(Rectangle::new(
                    (x, y).into(),
                    (width.max(0), height.max(0)).into(),
                ))
            }
            zwp_text_input_v3::Request::Commit => {
                input.commits = input.commits.wrapping_add(1);
                input.now = input.pending.clone();
                state.tell_field();
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut State, _: ClientId, object: &ZwpTextInputV3, _: &()) {
        state.text.inputs.retain(|input| input.object != *object);
        state.tell_field();
    }
}
