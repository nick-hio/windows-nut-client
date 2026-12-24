//! Run SetSuspendState in a short-lived child. The enabled privilege stays
//! local to the helper, and a blocked call cannot stall the monitor.
use anyhow::{Result, ensure};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_SUCCESS, GetLastError},
    Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
    },
    System::{
        Power::{IsPwrHibernateAllowed, SetSuspendState},
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

pub fn hibernate_available() -> bool {
    // SAFETY: this only queries the local Windows power policy.
    unsafe { IsPwrHibernateAllowed() }
}

pub fn run(hibernate: bool) -> Result<()> {
    // SAFETY: pointers are local, the process token is closed exactly once,
    // and no handles or privilege changes are shared with the parent.
    unsafe {
        // Let Windows decide whether sleep is supported. IsPwrSuspendAllowed
        // checks only S1–S3 and would veto S0 Modern Standby machines.
        if hibernate {
            ensure!(hibernate_available(), "Hibernation unavailable");
        }
        let mut privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            ..Default::default()
        };
        privileges.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        ensure!(
            LookupPrivilegeValueW(null(), SE_SHUTDOWN_NAME, &mut privileges.Privileges[0].Luid)
                != 0,
            "Missing shutdown privilege"
        );
        let mut token = null_mut();
        ensure!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token) != 0,
            "Cannot access process token"
        );
        let enabled = AdjustTokenPrivileges(token, 0, &privileges, 0, null_mut(), null_mut()) != 0
            && GetLastError() == ERROR_SUCCESS;
        CloseHandle(token);
        ensure!(enabled, "Cannot enable shutdown privilege");
        ensure!(
            SetSuspendState(hibernate, false, false),
            "Windows rejected suspend"
        );
    }
    Ok(())
}
