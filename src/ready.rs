//! One-shot readiness event shared by the update helper and replacement.
//! Rollback can acknowledge polling even when storage remains unavailable.
use anyhow::{Result, ensure};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::Threading::{
        CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForSingleObject,
    },
};

// v0.2.222 uses a bare Global\WNC-Ready-<nonce> and needs Windows service
// recovery as a fallback. New helpers can restart after blocked rollback.
pub const CANDIDATE_EVENT: &str = r"Global\WNC-Ready-Candidate-";
pub const RESTORE_EVENT: &str = r"Global\WNC-Ready-Restore-";
pub const BLOCKED_EVENT: &str = r"Global\WNC-Ready-Restore-Blocked-";

#[derive(Clone, Copy)]
pub enum Restart {
    Candidate,
    Restore,
    Blocked,
}

pub struct Ready {
    pub name: String,
    handle: OwnedHandle,
}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain([0]).collect()
}

fn owned(handle: HANDLE) -> std::io::Result<OwnedHandle> {
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: CreateEventW and OpenEventW return owned, closeable handles.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

impl Ready {
    pub fn create() -> Result<Self> {
        Self::for_restart(Restart::Candidate)
    }
    pub fn for_restart(mode: Restart) -> Result<Self> {
        let prefix = match mode {
            Restart::Candidate => CANDIDATE_EVENT,
            Restart::Restore => RESTORE_EVENT,
            Restart::Blocked => BLOCKED_EVENT,
        };
        Self::with_prefix(prefix)
    }
    fn with_prefix(prefix: &str) -> Result<Self> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce)?;
        let name = format!("{prefix}{:032x}", u128::from_le_bytes(nonce));
        // SAFETY: null selects the default ACL. The UTF-16 name is NUL terminated.
        let handle = owned(unsafe { CreateEventW(std::ptr::null(), 1, 0, wide(&name).as_ptr()) })?;
        Ok(Self { name, handle })
    }
    #[cfg(not(feature = "test-recorder"))]
    pub fn for_installer() -> Result<Self> {
        use windows_sys::Win32::{
            Foundation::LocalFree,
            Security::{Authorization::*, SECURITY_ATTRIBUTES},
        };
        let mut descriptor = std::ptr::null_mut();
        // The UAC prompt may use a different admin account. Only the owner
        // needs full access. Administrators signal and check for acknowledgment.
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce)?;
        let name = format!("Local\\WNC-Install-{:032x}", u128::from_le_bytes(nonce));
        unsafe {
            // SAFETY: the descriptor is allocated by Windows and remains live
            // until CreateEventW has copied it into the new kernel object.
            ensure!(
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    windows_sys::core::w!("D:(A;;GA;;;OW)(A;;0x100002;;;BA)"),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    std::ptr::null_mut()
                ) != 0,
                "Cannot secure installer event"
            );
            let attrs = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            // Auto-reset lets exactly one waiter claim the switch. The desktop
            // approves it or the installer cancels it after a timeout.
            let handle = owned(CreateEventW(&attrs, 0, 0, wide(&name).as_ptr()));
            LocalFree(descriptor);
            Ok(Self {
                name,
                handle: handle?,
            })
        }
    }
    pub fn signalled(&self) -> bool {
        // SAFETY: self keeps the event alive for the nonblocking wait.
        unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) == WAIT_OBJECT_0 }
    }
    pub fn activation(signal: &str) -> Result<Self> {
        use windows_sys::Win32::System::Threading::SYNCHRONIZATION_SYNCHRONIZE;
        let name = format!("{signal}-Activate");
        // SAFETY: the name is NUL terminated. Only the installer signals it.
        let handle =
            owned(unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide(&name).as_ptr()) })?;
        Ok(Self { name, handle })
    }
    fn open(name: &str) -> Result<OwnedHandle> {
        ensure!(
            name.starts_with("Global\\WNC-Ready-"),
            "Invalid readiness event"
        );
        // SAFETY: the event name is NUL terminated.
        Ok(owned(unsafe {
            OpenEventW(EVENT_MODIFY_STATE, 0, wide(name).as_ptr())
        })?)
    }
    pub fn is_candidate(name: &str) -> bool {
        name.starts_with(r"Global\WNC-Ready-")
            && !name.starts_with(crate::service::INSTALL_EVENT)
            && !name.starts_with(RESTORE_EVENT)
    }
    // Only suppress service failure actions while an update helper is
    // actually waiting. A missing or signalled event leaves recovery to SCM.
    pub fn awaiting_candidate(name: &str) -> bool {
        use windows_sys::Win32::{
            Foundation::WAIT_TIMEOUT, System::Threading::SYNCHRONIZATION_SYNCHRONIZE,
        };
        if !name.starts_with(CANDIDATE_EVENT) {
            return false;
        }
        // SAFETY: the name is NUL terminated and the handle outlives the wait.
        unsafe {
            owned(OpenEventW(
                SYNCHRONIZATION_SYNCHRONIZE,
                0,
                wide(name).as_ptr(),
            ))
            .is_ok_and(|h| WaitForSingleObject(h.as_raw_handle(), 0) == WAIT_TIMEOUT)
        }
    }
    pub fn helper_gone(name: &str) -> bool {
        Self::open(name).is_err_and(|e| {
            e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        })
    }
    pub fn signal(name: &str) -> Result<()> {
        let handle = Self::open(name)?;
        // SAFETY: the handle stays alive during SetEvent.
        ensure!(
            unsafe { SetEvent(handle.as_raw_handle()) } != 0,
            "Cannot signal update readiness"
        );
        Ok(())
    }
}

#[test]
fn released_helpers_use_these_event_names() {
    assert_eq!(CANDIDATE_EVENT, r"Global\WNC-Ready-Candidate-");
    assert_eq!(RESTORE_EVENT, r"Global\WNC-Ready-Restore-");
    assert_eq!(BLOCKED_EVENT, r"Global\WNC-Ready-Restore-Blocked-");
    assert!(!Ready::is_candidate(BLOCKED_EVENT));
    assert!(!Ready::is_candidate(RESTORE_EVENT));
}

#[test]
fn readiness_is_specific_to_one_launch() {
    let first = Ready::create().unwrap();
    let other = Ready::create().unwrap();
    assert!(!first.signalled());
    let legacy = Ready::with_prefix(r"Global\WNC-Ready-").unwrap();
    assert!(Ready::is_candidate(&legacy.name));
    assert!(!Ready::awaiting_candidate(&legacy.name));
    assert!(Ready::is_candidate(&first.name));
    assert!(Ready::awaiting_candidate(&first.name));
    assert!(!Ready::awaiting_candidate(
        &Ready::for_restart(Restart::Restore).unwrap().name
    ));
    assert!(!Ready::awaiting_candidate(
        &Ready::for_restart(Restart::Blocked).unwrap().name
    ));
    Ready::signal(&first.name).unwrap();
    assert!(!Ready::awaiting_candidate(&first.name));
    assert!(first.signalled() && !other.signalled());
    assert!(!Ready::helper_gone(&first.name));
    let name = first.name.clone();
    drop(first);
    assert!(Ready::helper_gone(&name));
    assert!(!Ready::awaiting_candidate(&name));
    assert!(!Ready::helper_gone("invalid"));
}

#[cfg(not(feature = "test-recorder"))]
#[test]
fn installer_timeout_and_desktop_approval_are_mutually_exclusive() {
    let event = Ready::for_installer().unwrap();
    assert!(!event.signalled());
    // SAFETY: the name is NUL terminated and both handles stay live.
    let installer =
        owned(unsafe { OpenEventW(EVENT_MODIFY_STATE | 0x100000, 0, wide(&event.name).as_ptr()) })
            .unwrap();
    assert_ne!(unsafe { SetEvent(installer.as_raw_handle()) }, 0);
    assert!(event.signalled());
    assert_eq!(
        unsafe { WaitForSingleObject(installer.as_raw_handle(), 0) },
        windows_sys::Win32::Foundation::WAIT_TIMEOUT
    );
    assert_ne!(unsafe { SetEvent(installer.as_raw_handle()) }, 0);
    assert_eq!(
        unsafe { WaitForSingleObject(installer.as_raw_handle(), 0) },
        WAIT_OBJECT_0
    );
    assert!(!event.signalled());
}
