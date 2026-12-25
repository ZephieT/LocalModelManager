//! Windows: one job object per engine.
//!
//! Every process an engine starts lands in the engine's job, so ending the job ends the
//! whole tree, however deep it is and whether or not the engine itself still runs. The
//! job is also set to end with its last handle. This process holds the only one, so
//! when the manager goes away (quit, crash, Task Manager), Windows closes the handle and
//! stops the engine: nothing has to run in the manager for that.

use std::io::{Error, Result};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenThread, ResumeThread, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    THREAD_SUSPEND_RESUME,
};

/// A handle that is closed when dropped.
struct Owned(HANDLE);

// SAFETY: these handles are plain kernel references; Windows allows using and closing
// them from any thread.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid handle owned by this value alone.
        unsafe { CloseHandle(self.0) };
    }
}

fn check(ok: i32) -> Result<()> {
    if ok == 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Dropping the job stops every process still in it.
pub struct Job(Owned);

impl Job {
    /// An empty job. The handle isn't inheritable: a copy in an engine would keep the
    /// job alive after the manager is gone.
    pub fn new() -> Result<Self> {
        // SAFETY: null arguments ask for a job without a name and with default security;
        // `info` is a plain structure of the size passed with it.
        unsafe {
            let handle = CreateJobObjectW(null(), null());
            if handle.is_null() {
                return Err(Error::last_os_error());
            }
            let job = Self(Owned(handle));
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            check(SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ))?;
            Ok(job)
        }
    }

    /// Puts a process in the job. Processes it starts from now on join by themselves.
    pub fn assign(&self, process: HANDLE) -> Result<()> {
        // SAFETY: the job handle is valid; an invalid process handle is reported as an error.
        check(unsafe { AssignProcessToJobObject(self.0 .0, process) })
    }

    /// Processes still running in the job; None if Windows can't say.
    pub fn running(&self) -> Option<u32> {
        // SAFETY: `info` is a plain structure of the size passed with it.
        unsafe {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = zeroed();
            check(QueryInformationJobObject(
                self.0 .0,
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                null_mut(),
            ))
            .ok()?;
            Some(info.ActiveProcesses)
        }
    }

    /// Ends every process in the job at once.
    pub fn terminate(&self) -> Result<()> {
        // SAFETY: the job handle is valid.
        check(unsafe { TerminateJobObject(self.0 .0, 1) })
    }

    /// Waits until the job is empty, for at most `limit`. False if something still runs.
    pub async fn wait_empty(&self, limit: Duration) -> bool {
        let start = Instant::now();
        while self.running().is_some_and(|n| n > 0) {
            if start.elapsed() >= limit {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        true
    }
}

/// Lets a process created with CREATE_SUSPENDED run. The standard library drops the
/// handle of its first thread, so the thread is looked up again.
pub fn resume(pid: u32) -> Result<()> {
    // SAFETY: `entry` carries its own size as the API requires; every handle is checked
    // before use and closed by `Owned`.
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if handle == INVALID_HANDLE_VALUE {
            return Err(Error::last_os_error());
        }
        let snapshot = Owned(handle);
        let mut entry: THREADENTRY32 = zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut resumed = false;
        let mut more = Thread32First(snapshot.0, &mut entry);
        while more != 0 {
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if thread.is_null() {
                    return Err(Error::last_os_error());
                }
                let thread = Owned(thread);
                if ResumeThread(thread.0) == u32::MAX {
                    return Err(Error::last_os_error());
                }
                resumed = true;
            }
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            more = Thread32Next(snapshot.0, &mut entry);
        }
        if resumed {
            Ok(())
        } else {
            Err(Error::other("the new process has no thread to start"))
        }
    }
}

/// Ends processes that aren't in a job of ours, in the order given, and waits until they
/// are gone, for at most `limit` altogether.
pub fn kill(pids: &[u32], limit: Duration) {
    let start = Instant::now();
    let mut ending = Vec::new();
    for &pid in pids {
        // SAFETY: a null handle (already gone, or not ours to end) is skipped.
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                continue;
            }
            let process = Owned(handle);
            if TerminateProcess(process.0, 1) != 0 {
                ending.push(process);
            }
        }
    }
    for process in ending {
        let left = limit.saturating_sub(start.elapsed()).as_millis() as u32;
        // SAFETY: the handle is valid and was opened for waiting.
        unsafe { WaitForSingleObject(process.0, left) };
    }
}
