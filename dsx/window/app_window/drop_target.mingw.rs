//! What is dropped on a window from the host's other programs.
//!
//! Each task window is an OLE drop target. A drop of files hands their paths to the window
//! host's [`DropHandler`], which sends them on without making the window wait; where each
//! file goes is the subsystem's. Folders are left out; only files cross.
//!
//! A guest whose apps are desktop apps takes a drag as they do ([`DragsOver`]): the app under the
//! pointer hears of it on the way, says whether it takes it, and reads what it wants of it.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use dsx_hal::clipboard_formats::HostFormat;
use dsx_hal::clipboard_window::{from_windows, numbers_of};

use crate::drag::DropAction;

use windows::core::{implement, Ref, Result as ComResult};
use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium,
    RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

/// What happens to the files dropped on the window of a task: `(task_id, paths)`.
pub type DropHandler = Arc<dyn Fn(i32, Vec<PathBuf>) + Send + Sync>;

/// Who hears of a drag over the windows of a guest whose apps are desktop apps. It is called on
/// the windows' thread and waits for nobody.
pub trait DragsOver: Send + Sync {
    /// A drag came over the window of `task_id`, with these formats and files.
    fn came(&self, task_id: i32, formats: Vec<HostFormat>, files: Vec<PathBuf>);
    /// It is here in the window's client area. Gives what a drop would do, as the app said last.
    fn over(&self, task_id: i32, at: (i32, i32)) -> DropAction;
    /// It left the window, or was given up.
    fn left(&self, task_id: i32);
    /// It was let go where it was last. `content` is all of it but the files, in the guests' form:
    /// the program it is from has it no longer than this call.
    fn dropped(&self, task_id: i32, content: Vec<(HostFormat, Vec<u8>)>);
}

static DRAGS_OVER: OnceLock<Arc<dyn DragsOver>> = OnceLock::new();

/// Has `hearer` hear of every drag over this program's windows. Said once, before the first opens.
pub fn hear_drags(hearer: Arc<dyn DragsOver>) {
    // A second one is not heard: the windows that are open have the first.
    let _ = DRAGS_OVER.set(hearer);
}

/// Whether drags are heard of ([`hear_drags`]).
pub fn are_drags_heard() -> bool {
    DRAGS_OVER.get().is_some()
}

/// Makes this thread able to take drops. Called once on the window thread, before any
/// window is registered; an error means the windows take no drops.
pub fn prepare_thread() -> Result<(), String> {
    // SAFETY: called on the window thread, which then runs a message loop.
    unsafe { OleInitialize(None) }
        .map_err(|e| format!("the windows cannot take dropped files: {e}"))
}

/// Registers `hwnd`, the window of `task_id`, as a drop target that hands what is dropped to
/// `handler`.
pub fn register(hwnd: isize, task_id: i32, handler: DropHandler) -> Result<(), String> {
    let target: IDropTarget = DropTarget { task_id, handler }.into();
    // SAFETY: a window of this thread, and a target COM keeps alive while it is registered.
    unsafe { RegisterDragDrop(HWND(hwnd as *mut _), &target) }
        .map_err(|e| format!("task {task_id}'s window cannot take dropped files: {e}"))
}

/// Registers `hwnd`, the window of `task_id`, for whoever hears of drags ([`hear_drags`]).
pub fn register_heard(hwnd: isize, task_id: i32) -> Result<(), String> {
    let Some(hearer) = DRAGS_OVER.get().cloned() else {
        return Ok(());
    };
    let target: IDropTarget = HeardTarget {
        hwnd,
        task_id,
        hearer,
    }
    .into();
    // SAFETY: a window of this thread, and a target COM keeps alive while it is registered.
    unsafe { RegisterDragDrop(HWND(hwnd as *mut _), &target) }
        .map_err(|e| format!("task {task_id}'s window takes no drags: {e}"))
}

/// Takes `hwnd` off the drop targets, as it closes.
pub fn revoke(hwnd: isize) {
    // SAFETY: a window of this thread; one never registered only fails.
    let _ = unsafe { RevokeDragDrop(HWND(hwnd as *mut _)) };
}

#[implement(IDropTarget)]
struct DropTarget {
    task_id: i32,
    handler: DropHandler,
}

/// The paths of the files in `data`, if it carries files (`CF_HDROP`).
fn dropped_paths(data: &IDataObject) -> Option<Vec<PathBuf>> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: a valid FORMATETC; the medium is released below.
    let mut medium = unsafe { data.GetData(&format) }.ok()?;
    // SAFETY: a CF_HDROP medium holds an HDROP in its global handle.
    let drop = HDROP(unsafe { medium.u.hGlobal.0 });
    // SAFETY: asking for the count with no buffer.
    let count = unsafe { DragQueryFileW(drop, u32::MAX, None) };
    let mut paths = Vec::with_capacity(count as usize);
    for index in 0..count {
        // SAFETY: asking for the length of one name, then the name into a buffer that holds it.
        let len = unsafe { DragQueryFileW(drop, index, None) } as usize;
        let mut name = vec![0u16; len + 1];
        let written = unsafe { DragQueryFileW(drop, index, Some(&mut name)) } as usize;
        paths.push(PathBuf::from(String::from_utf16_lossy(&name[..written])));
    }
    // SAFETY: the medium GetData gave, released once.
    unsafe { ReleaseStgMedium(&mut medium) };
    Some(paths)
}

/// The effect a drag over the window has: a copy when it carries files.
fn effect_of(data: Option<&IDataObject>) -> DROPEFFECT {
    match data.and_then(dropped_paths) {
        Some(paths) if !paths.is_empty() => DROPEFFECT_COPY,
        _ => DROPEFFECT_NONE,
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> ComResult<()> {
        if !effect.is_null() {
            // SAFETY: OLE passes a valid effect to write.
            unsafe { *effect = effect_of(data.as_ref()) };
        }
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> ComResult<()> {
        if !effect.is_null() {
            // SAFETY: OLE passes a valid effect to write; it keeps the one DragEnter chose when
            // the target says copy, which every drag of files gets.
            unsafe { *effect = DROPEFFECT_COPY };
        }
        Ok(())
    }

    fn DragLeave(&self) -> ComResult<()> {
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> ComResult<()> {
        let paths = data.as_ref().and_then(dropped_paths).unwrap_or_default();
        if !effect.is_null() {
            // SAFETY: OLE passes a valid effect to write.
            unsafe {
                *effect = if paths.is_empty() {
                    DROPEFFECT_NONE
                } else {
                    DROPEFFECT_COPY
                }
            };
        }
        if !paths.is_empty() {
            (self.handler)(self.task_id, paths);
        }
        Ok(())
    }
}

/// The target of a window whose app hears of the drag itself.
#[implement(IDropTarget)]
struct HeardTarget {
    hwnd: isize,
    task_id: i32,
    hearer: Arc<dyn DragsOver>,
}

/// `number` of a drag's data, in a block of memory.
fn block(number: u32) -> FORMATETC {
    FORMATETC {
        cfFormat: number as u16,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// The formats a drag has that a guest knows.
fn formats_of(data: &IDataObject) -> Vec<HostFormat> {
    // SAFETY: a valid FORMATETC, only asked about.
    let has = |number: u32| unsafe { data.QueryGetData(&block(number)) }.is_ok();
    let mut formats = HostFormat::ALL.to_vec();
    formats.retain(|format| numbers_of(*format).into_iter().any(has));
    formats
}

/// The content of `data` under `number`.
fn bytes_of(data: &IDataObject, number: u32) -> Option<Vec<u8>> {
    // SAFETY: a valid FORMATETC; the medium is released below, and its block is read only between
    // its lock and unlock, within its size.
    unsafe {
        let mut medium = data.GetData(&block(number)).ok()?;
        let global = medium.u.hGlobal;
        let from = GlobalLock(global) as *const u8;
        let bytes = (!from.is_null())
            .then(|| std::slice::from_raw_parts(from, GlobalSize(global)).to_vec());
        let _ = GlobalUnlock(global);
        ReleaseStgMedium(&mut medium);
        bytes
    }
}

/// All of `data` but its files, in the guests' form.
fn content_of(data: &IDataObject) -> Vec<(HostFormat, Vec<u8>)> {
    let read = |format: HostFormat| {
        let content = numbers_of(format)
            .into_iter()
            .find_map(|number| from_windows(format, number, bytes_of(data, number)?))?;
        Some((format, content))
    };
    (formats_of(data).into_iter())
        .filter(|format| *format != HostFormat::Files)
        .filter_map(read)
        .collect()
}

impl HeardTarget {
    /// Tells where the drag is, and OLE what a drop does there. It is a copy, whatever the app does
    /// with it: a source that hears of a move takes away what it has.
    ///
    /// # Safety
    ///
    /// `effect` is null or OLE's, which has what the source allows in it.
    unsafe fn at(&self, point: &POINTL, effect: *mut DROPEFFECT) {
        let mut at = POINT {
            x: point.x,
            y: point.y,
        };
        let _ = ScreenToClient(HWND(self.hwnd as *mut _), &mut at);
        let does = self.hearer.over(self.task_id, (at.x, at.y));
        if let Some(effect) = effect.as_mut() {
            let copies = does != DropAction::None && effect.contains(DROPEFFECT_COPY);
            *effect = if copies {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
        }
    }
}

impl IDropTarget_Impl for HeardTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> ComResult<()> {
        let (formats, files) = data.as_ref().map_or_else(Default::default, |data| {
            (formats_of(data), dropped_paths(data).unwrap_or_default())
        });
        self.hearer.came(self.task_id, formats, files);
        // SAFETY: OLE's own effect.
        unsafe { self.at(point, effect) };
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> ComResult<()> {
        // SAFETY: as above.
        unsafe { self.at(point, effect) };
        Ok(())
    }

    fn DragLeave(&self) -> ComResult<()> {
        self.hearer.left(self.task_id);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> ComResult<()> {
        // SAFETY: as above.
        unsafe { self.at(point, effect) };
        let content = data.as_ref().map(content_of).unwrap_or_default();
        self.hearer.dropped(self.task_id, content);
        Ok(())
    }
}
