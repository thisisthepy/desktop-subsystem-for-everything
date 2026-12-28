//! The processors of a Windows host: up to 64 to a group, and a thread runs in one group at a
//! time. The count takes every group; a thread is placed in a group by its group affinity,
//! with its processor as the ideal one.

use super::{Mask, Place};
use windows_sys::Win32::System::Kernel::PROCESSOR_NUMBER;
use windows_sys::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, RelationGroup, GROUP_AFFINITY, GROUP_RELATIONSHIP,
    PROCESSOR_GROUP_INFO, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows_sys::Win32::System::Threading::{
    GetActiveProcessorCount, GetCurrentThread, SetThreadGroupAffinity, SetThreadIdealProcessorEx,
    ALL_PROCESSOR_GROUPS,
};

pub(super) fn count() -> usize {
    // SAFETY: the call takes a value only.
    unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) as usize }
}

pub(super) fn groups() -> Vec<Mask> {
    let mut length = 0u32;
    // SAFETY: with no room, the call only says how much it needs.
    unsafe { GetLogicalProcessorInformationEx(RelationGroup, std::ptr::null_mut(), &mut length) };
    // Words, so that the structures in it are aligned.
    let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
    // SAFETY: the buffer has room for `length` bytes.
    let read = unsafe {
        GetLogicalProcessorInformationEx(RelationGroup, buffer.as_mut_ptr().cast(), &mut length)
    };
    // The entry's head and its groups' head, before the first group.
    let head = std::mem::offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Anonymous)
        + std::mem::offset_of!(GROUP_RELATIONSHIP, GroupInfo);
    if read == 0 || (length as usize) < head {
        return Vec::new();
    }
    let entry = buffer
        .as_ptr()
        .cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>();
    // SAFETY: the system wrote one entry of the groups' relationship at the start, aligned.
    let (relationship, groups) = unsafe {
        let group = std::ptr::addr_of!((*entry).Anonymous.Group);
        ((*entry).Relationship, group)
    };
    if relationship != RelationGroup {
        return Vec::new();
    }
    // SAFETY: as above; the entry's groups follow one another, `ActiveGroupCount` of them,
    // inside the `length` bytes the system wrote.
    unsafe {
        let active = usize::from((*groups).ActiveGroupCount);
        let first = std::ptr::addr_of!((*groups).GroupInfo).cast::<PROCESSOR_GROUP_INFO>();
        let end = buffer.as_ptr().cast::<u8>().add(length as usize);
        (0..active)
            .map(|index| first.add(index))
            .take_while(|info| info.add(1).cast::<u8>() <= end)
            .map(|info| (*info).ActiveProcessorMask as Mask)
            .collect()
    }
}

/// The group affinity the thread had before it was placed.
pub(super) struct Before(GROUP_AFFINITY);

impl Drop for Before {
    fn drop(&mut self) {
        // SAFETY: the affinity is the one the system gave this thread before.
        unsafe { SetThreadGroupAffinity(GetCurrentThread(), &self.0, std::ptr::null_mut()) };
    }
}

pub(super) fn place(place: Place) -> Option<Before> {
    let affinity = GROUP_AFFINITY {
        Mask: place.mask as usize,
        Group: place.group,
        Reserved: [0; 3],
    };
    let mut before = GROUP_AFFINITY::default();
    // SAFETY: the affinity names processors the system says are active in that group.
    if unsafe { SetThreadGroupAffinity(GetCurrentThread(), &affinity, &mut before) } == 0 {
        return None;
    }
    #[cfg(feature = "counts")]
    if super::Trial::asked() != super::Trial::Now {
        return Some(Before(before));
    }
    let ideal = PROCESSOR_NUMBER {
        Group: place.group,
        Number: place.number,
        Reserved: 0,
    };
    // Only a preference: the thread runs on another processor of the group when that one is
    // busy, and the placement holds whether this takes or not.
    // SAFETY: the processor is one of the group's.
    unsafe { SetThreadIdealProcessorEx(GetCurrentThread(), &ideal, std::ptr::null_mut()) };
    Some(Before(before))
}
