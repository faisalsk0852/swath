//! Drags a folder out of one of our windows, as the Explorer does. This is how a person adds the
//! extension to Chrome and Edge.
use crate::owner::wide;
use std::{ffi::c_void, io, path::Path, ptr::null_mut};
use windows_sys::{
    Win32::{
        Foundation::{DRAGDROP_S_DROP, HWND},
        System::Ole::{DROPEFFECT_COPY, DROPEFFECT_NONE, OleInitialize, OleUninitialize},
        UI::Shell::{
            Common::ITEMIDLIST, ILClone, ILFindLastID, ILFree, ILRemoveLastID, SHCreateDataObject, SHDoDragDrop,
            SHParseDisplayName,
        },
    },
    core::{GUID, HRESULT},
};

const IID_DATA_OBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);

/// Call it on the thread of `window` while the left mouse button is down. It returns when the
/// button is up again or Esc was pressed, and says whether the place under the mouse took the
/// folder. That is not yet a connected browser: with Developer mode off, for example, nothing follows.
pub fn drag_folder(window: HWND, folder: &Path) -> io::Result<bool> {
    let _ole = Ole::new()?;
    let mut item = Item(null_mut());
    check(unsafe { SHParseDisplayName(wide(folder).as_ptr(), null_mut(), &mut item.0, 0, null_mut()) })?;
    // Named from its parent, or the object does not offer it as a file, which is what browsers look for.
    let parent = Item(unsafe { ILClone(item.0) });
    let mut data = Com(null_mut());
    check(unsafe {
        ILRemoveLastID(parent.0);
        let name = ILFindLastID(item.0).cast_const();
        SHCreateDataObject(parent.0, 1, &name, null_mut(), &IID_DATA_OBJECT, &mut data.0)
    })?;
    let mut effect = DROPEFFECT_NONE;
    let end = unsafe { SHDoDragDrop(window, data.0, null_mut(), DROPEFFECT_COPY, &mut effect) };
    check(end)?;
    Ok(end == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE)
}

fn check(result: HRESULT) -> io::Result<()> {
    if result < 0 { Err(io::Error::from_raw_os_error(result)) } else { Ok(()) }
}

/// Counted by Windows, so it does no harm when the thread has it already.
struct Ole;
impl Ole {
    fn new() -> io::Result<Ole> {
        check(unsafe { OleInitialize(null_mut()) }).map(|()| Ole)
    }
}
impl Drop for Ole {
    fn drop(&mut self) {
        unsafe { OleUninitialize() }
    }
}

struct Item(*mut ITEMIDLIST);
impl Drop for Item {
    fn drop(&mut self) {
        unsafe { ILFree(self.0) } // also takes null
    }
}

struct Com(*mut c_void);
impl Drop for Com {
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }
        // IUnknown: QueryInterface, AddRef, Release.
        unsafe {
            let methods = *self.0.cast::<*const unsafe extern "system" fn(*mut c_void) -> u32>();
            (*methods.add(2))(self.0);
        }
    }
}
