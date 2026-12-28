//! Windows Job Object + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` + `CREATE_SUSPENDED`
//! process tree primitive with rollback ownership preservation and `CancelIoEx` pipe drain.

use std::ffi::{OsStr, OsString, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::{BgJobError, DESCENDANT_EXIT_TIMEOUT, Job, SpawnError, SpawnSpec};

type Handle = *mut c_void;

const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
const CREATE_SUSPENDED: u32 = 0x0000_0004;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION: u32 = 1;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
const WAIT_OBJECT_0: u32 = 0x0000_0000;
const INFINITE: u32 = 0xFFFF_FFFF;
const GENERIC_READ: u32 = 0x8000_0000;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const OPEN_EXISTING: u32 = 3;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

static SPAWN_LOCK: Mutex<()> = Mutex::new(());

#[repr(C)]
struct SecurityAttributes {
    length: u32,
    security_descriptor: *mut c_void,
    inherit_handle: i32,
}

#[repr(C)]
#[derive(Default)]
struct StartupInfoW {
    cb: u32,
    lp_reserved: *mut u16,
    lp_desktop: *mut u16,
    lp_title: *mut u16,
    dw_x: u32,
    dw_y: u32,
    dw_x_size: u32,
    dw_y_size: u32,
    dw_x_count_chars: u32,
    dw_y_count_chars: u32,
    dw_fill_attribute: u32,
    dw_flags: u32,
    w_show_window: u16,
    cb_reserved2: u16,
    lp_reserved2: *mut u8,
    h_std_input: Handle,
    h_std_output: Handle,
    h_std_error: Handle,
}

#[repr(C)]
struct StartupInfoExW {
    startup_info: StartupInfoW,
    lp_attribute_list: *mut c_void,
}

#[repr(C)]
#[derive(Default)]
struct ProcessInformation {
    h_process: Handle,
    h_thread: Handle,
    dw_process_id: u32,
    dw_thread_id: u32,
}

#[repr(C)]
#[derive(Default)]
struct JobObjectBasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
#[derive(Default)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[repr(C)]
#[derive(Default)]
struct JobObjectExtendedLimitInformation {
    basic_limit_information: JobObjectBasicLimitInformation,
    io_info: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[repr(C)]
#[derive(Default)]
struct JobObjectBasicAccountingInformation {
    total_user_time: i64,
    total_kernel_time: i64,
    this_period_total_user_time: i64,
    this_period_total_kernel_time: i64,
    total_page_fault_count: u32,
    total_processes: u32,
    active_processes: u32,
    total_terminated_processes: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreatePipe(
        h_read: *mut Handle,
        h_write: *mut Handle,
        lp_pipe_attrs: *const SecurityAttributes,
        n_size: u32,
    ) -> i32;
    fn SetHandleInformation(h_object: Handle, dw_mask: u32, dw_flags: u32) -> i32;
    fn CreateFileW(
        lp_file_name: *const u16,
        dw_desired_access: u32,
        dw_share_mode: u32,
        lp_security_attributes: *const SecurityAttributes,
        dw_creation_disposition: u32,
        dw_flags_and_attributes: u32,
        h_template_file: Handle,
    ) -> Handle;
    fn InitializeProcThreadAttributeList(
        lp_attribute_list: *mut c_void,
        dw_attribute_count: u32,
        dw_flags: u32,
        lp_size: *mut usize,
    ) -> i32;
    fn UpdateProcThreadAttribute(
        lp_attribute_list: *mut c_void,
        dw_flags: u32,
        attribute: usize,
        lp_value: *mut c_void,
        cb_size: usize,
        lp_previous_value: *mut c_void,
        lp_return_size: *mut usize,
    ) -> i32;
    fn DeleteProcThreadAttributeList(lp_attribute_list: *mut c_void);
    fn CreateProcessW(
        lp_application_name: *const u16,
        lp_command_line: *mut u16,
        lp_process_attributes: *const SecurityAttributes,
        lp_thread_attributes: *const SecurityAttributes,
        b_inherit_handles: i32,
        dw_creation_flags: u32,
        lp_environment: *mut c_void,
        lp_current_directory: *const u16,
        lp_startup_info: *const StartupInfoW,
        lp_process_information: *mut ProcessInformation,
    ) -> i32;
    fn CreateJobObjectW(
        lp_job_attributes: *const SecurityAttributes,
        lp_name: *const u16,
    ) -> Handle;
    fn SetInformationJobObject(
        h_job: Handle,
        job_object_info_class: u32,
        lp_job_object_info: *const c_void,
        cb_job_object_info_length: u32,
    ) -> i32;
    fn QueryInformationJobObject(
        h_job: Handle,
        job_object_info_class: u32,
        lp_job_object_info: *mut c_void,
        cb_job_object_info_length: u32,
        lp_return_length: *mut u32,
    ) -> i32;
    fn AssignProcessToJobObject(h_job: Handle, h_process: Handle) -> i32;
    fn TerminateJobObject(h_job: Handle, u_exit_code: u32) -> i32;
    fn TerminateProcess(h_process: Handle, u_exit_code: u32) -> i32;
    fn ResumeThread(h_thread: Handle) -> u32;
    fn WaitForSingleObject(h_handle: Handle, dw_milliseconds: u32) -> u32;
    fn GetExitCodeProcess(h_process: Handle, lp_exit_code: *mut u32) -> i32;
    fn ReadFile(
        h_file: Handle,
        lp_buffer: *mut c_void,
        n_number_of_bytes_to_read: u32,
        lp_number_of_bytes_read: *mut u32,
        lp_overlapped: *mut c_void,
    ) -> i32;
    fn PeekNamedPipe(
        h_named_pipe: Handle,
        lp_buffer: *mut c_void,
        n_buffer_size: u32,
        lp_bytes_read: *mut u32,
        lp_total_bytes_avail: *mut u32,
        lp_bytes_left_this_message: *mut u32,
    ) -> i32;
    fn CancelIoEx(h_file: Handle, lp_overlapped: *mut c_void) -> i32;
}

#[derive(Debug)]
pub struct PipeReader {
    handle: Arc<OwnedHandle>,
}

impl PipeReader {
    /// With a single reader, ReadFile never waits after PeekNamedPipe reports
    /// enough available bytes. Dropping this future closes the read handle.
    pub(crate) async fn consume(self, mut capture: impl FnMut(&[u8])) -> io::Result<()> {
        let mut buf = [0u8; 8192];
        loop {
            let mut available = 0;
            let ok = unsafe {
                PeekNamedPipe(
                    self.handle.as_raw_handle() as Handle,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                    &mut available,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                let err = io::Error::last_os_error();
                return if err.kind() == io::ErrorKind::BrokenPipe {
                    Ok(())
                } else {
                    Err(err)
                };
            }
            if available == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            let mut read = 0;
            let ok = unsafe {
                ReadFile(
                    self.handle.as_raw_handle() as Handle,
                    buf.as_mut_ptr().cast(),
                    available.min(buf.len() as u32),
                    &mut read,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                let err = io::Error::last_os_error();
                return if err.kind() == io::ErrorKind::BrokenPipe {
                    Ok(())
                } else {
                    Err(err)
                };
            }
            if read == 0 {
                return Ok(());
            }
            capture(&buf[..read as usize]);
            tokio::task::consume_budget().await;
        }
    }

    pub(super) async fn pump_to_job(self, job: Arc<Job>, mut stop_rx: watch::Receiver<bool>) {
        let handle = Arc::clone(&self.handle);
        let cancel_handle = Arc::clone(&self.handle);
        let cancel_task = tokio::spawn(async move {
            loop {
                if *stop_rx.borrow() {
                    let _ = unsafe {
                        CancelIoEx(cancel_handle.as_raw_handle() as Handle, ptr::null_mut())
                    };
                    break;
                }
                if stop_rx.changed().await.is_err() {
                    break;
                }
            }
        });

        let _ = tokio::task::spawn_blocking(move || {
            let mut buf = [0u8; 8192];
            loop {
                let mut read = 0u32;
                let ok = unsafe {
                    ReadFile(
                        handle.as_raw_handle() as Handle,
                        buf.as_mut_ptr().cast::<c_void>(),
                        buf.len() as u32,
                        &mut read,
                        ptr::null_mut(),
                    )
                };
                if ok == 0 || read == 0 {
                    break;
                }
                job.append_output_internal(&buf[..read as usize]);
            }
        })
        .await;
        cancel_task.abort();
    }
}

#[derive(Debug)]
pub struct ProcessTree {
    process: Option<Arc<OwnedHandle>>,
    job: Option<Arc<OwnedHandle>>,
    stdout: Option<PipeReader>,
    stderr: Option<PipeReader>,
    clean: bool,
}

// Raw Windows HANDLEs owned via OwnedHandle are safe to move between threads.
unsafe impl Send for ProcessTree {}

impl ProcessTree {
    pub fn spawn(spec: &SpawnSpec) -> Result<Self, SpawnError> {
        spawn_inner(spec, SpawnFault::None)
    }

    pub(crate) fn spawn_guarded(
        spec: &SpawnSpec,
        raw_tail: Option<&str>,
        authorize: impl FnOnce() -> Result<(), SpawnError>,
    ) -> Result<Self, SpawnError> {
        spawn_inner_guarded(spec, SpawnFault::None, raw_tail, &[], authorize)
    }

    pub(super) fn spawn_with_overrides(
        spec: &SpawnSpec,
        env_overrides: &[(String, String)],
    ) -> Result<Self, SpawnError> {
        spawn_inner_guarded(spec, SpawnFault::None, None, env_overrides, || Ok(()))
    }

    pub fn take_stdout(&mut self) -> Option<PipeReader> {
        self.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<PipeReader> {
        self.stderr.take()
    }

    pub async fn wait_leader_exit(&mut self) -> Result<i32, BgJobError> {
        let Some(proc_h) = self.process.as_ref().map(Arc::clone) else {
            return Ok(0);
        };
        tokio::task::spawn_blocking(move || {
            let w = unsafe { WaitForSingleObject(proc_h.as_raw_handle() as Handle, INFINITE) };
            if w != WAIT_OBJECT_0 {
                return Err(BgJobError::KillFailed(format!(
                    "WaitForSingleObject failed: {w}"
                )));
            }
            let mut code = 0u32;
            let ok = unsafe { GetExitCodeProcess(proc_h.as_raw_handle() as Handle, &mut code) };
            if ok == 0 {
                return Err(BgJobError::KillFailed(format!(
                    "GetExitCodeProcess failed: {}",
                    io::Error::last_os_error()
                )));
            }
            Ok(code as i32)
        })
        .await
        .map_err(|e| BgJobError::KillFailed(format!("wait task failed: {e}")))?
    }

    pub async fn terminate_and_verify_reap(&mut self) -> Result<(), String> {
        if self.clean {
            return Ok(());
        }
        let job = self.job.clone();
        let proc_h = self.process.as_ref().map(Arc::clone);
        let res = tokio::task::spawn_blocking(move || {
            verify_terminate_windows(
                job.as_ref().map(|h| h.as_raw_handle() as Handle),
                proc_h.as_deref(),
                DESCENDANT_EXIT_TIMEOUT,
            )
        })
        .await
        .map_err(|e| format!("terminate task failed: {e}"))?;

        match res {
            Ok(()) => {
                self.clean = true;
                self.process = None;
                self.job = None;
                Ok(())
            }
            Err(err) => Err(err),
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        if !self.clean {
            if let Some(job) = &self.job {
                let _ = unsafe { TerminateJobObject(job.as_raw_handle() as Handle, 1) };
            } else if let Some(proc_h) = &self.process {
                let _ = unsafe { TerminateProcess(proc_h.as_raw_handle() as Handle, 1) };
            }
        }
    }
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
enum SpawnFault {
    None,
    AssignJobFail,
    ResumeFail,
    AssignJobFailAndRollbackTimeout,
}

fn verify_terminate_windows(
    job: Option<Handle>,
    proc_h: Option<&OwnedHandle>,
    timeout: Duration,
) -> Result<(), String> {
    if let Some(h_job) = job {
        let ok = unsafe { TerminateJobObject(h_job, 1) };
        if ok == 0 {
            if let Some(p) = proc_h {
                let _ = unsafe { TerminateProcess(p.as_raw_handle() as Handle, 1) };
            }
            return Err(format!(
                "TerminateJobObject failed: {}",
                io::Error::last_os_error()
            ));
        }
        let deadline = Instant::now() + timeout;
        loop {
            let mut acct = JobObjectBasicAccountingInformation::default();
            let q_ok = unsafe {
                QueryInformationJobObject(
                    h_job,
                    JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION,
                    (&mut acct as *mut JobObjectBasicAccountingInformation).cast::<c_void>(),
                    std::mem::size_of::<JobObjectBasicAccountingInformation>() as u32,
                    ptr::null_mut(),
                )
            };
            if q_ok == 0 {
                return Err(format!(
                    "QueryInformationJobObject failed: {}",
                    io::Error::last_os_error()
                ));
            }
            if acct.active_processes == 0 {
                break;
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "job still has {} active processes after {:?}",
                    acct.active_processes, timeout
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    } else if let Some(p) = proc_h {
        let ok = unsafe { TerminateProcess(p.as_raw_handle() as Handle, 1) };
        if ok == 0 {
            // Check if process already exited before failing.
            let w = unsafe { WaitForSingleObject(p.as_raw_handle() as Handle, 0) };
            if w != WAIT_OBJECT_0 {
                return Err(format!(
                    "TerminateProcess failed: {}",
                    io::Error::last_os_error()
                ));
            }
        }
    }

    if let Some(p) = proc_h {
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(2000);
        let w = unsafe { WaitForSingleObject(p.as_raw_handle() as Handle, ms) };
        if w != WAIT_OBJECT_0 {
            return Err(format!("WaitForSingleObject(hProcess) returned {w}"));
        }
    }
    Ok(())
}

fn spawn_inner(spec: &SpawnSpec, fault: SpawnFault) -> Result<ProcessTree, SpawnError> {
    spawn_inner_guarded(spec, fault, None, &[], || Ok(()))
}

fn spawn_inner_guarded(
    spec: &SpawnSpec,
    fault: SpawnFault,
    raw_tail: Option<&str>,
    env_overrides: &[(String, String)],
    authorize: impl FnOnce() -> Result<(), SpawnError>,
) -> Result<ProcessTree, SpawnError> {
    let _guard = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let (out_r, out_w) = create_pipe_inheritable_write()?;
    let (err_r, err_w) = create_pipe_inheritable_write()?;
    let nul_in = open_inheritable_nul()?;

    let h_job_raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if h_job_raw.is_null() {
        return Err(SpawnError {
            message: format!("CreateJobObjectW: {}", io::Error::last_os_error()),
            uncleaned: None,
        });
    }
    let h_job = unsafe { OwnedHandle::from_raw_handle(h_job_raw as RawHandle) };
    let mut ext = JobObjectExtendedLimitInformation::default();
    ext.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let set_ok = unsafe {
        SetInformationJobObject(
            h_job.as_raw_handle() as Handle,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            (&ext as *const JobObjectExtendedLimitInformation).cast::<c_void>(),
            std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
        )
    };
    if set_ok == 0 {
        return Err(SpawnError {
            message: format!("SetInformationJobObject: {}", io::Error::last_os_error()),
            uncleaned: None,
        });
    }

    let mut handles_to_inherit: [Handle; 3] = [
        nul_in.as_raw_handle() as Handle,
        out_w.as_raw_handle() as Handle,
        err_w.as_raw_handle() as Handle,
    ];

    let mut attr_size = 0usize;
    let _ = unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut attr_size) };
    let mut attr_buf = vec![0u8; attr_size.max(64)];
    let attr_list = attr_buf.as_mut_ptr().cast::<c_void>();
    if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
        return Err(SpawnError {
            message: format!(
                "InitializeProcThreadAttributeList: {}",
                io::Error::last_os_error()
            ),
            uncleaned: None,
        });
    }

    struct AttrListGuard(*mut c_void);
    impl Drop for AttrListGuard {
        fn drop(&mut self) {
            unsafe { DeleteProcThreadAttributeList(self.0) };
        }
    }
    let _attr_guard = AttrListGuard(attr_list);

    if unsafe {
        UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            handles_to_inherit.as_mut_ptr().cast::<c_void>(),
            std::mem::size_of_val(&handles_to_inherit),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(SpawnError {
            message: format!("UpdateProcThreadAttribute: {}", io::Error::last_os_error()),
            uncleaned: None,
        });
    }

    let si_ex = StartupInfoExW {
        startup_info: StartupInfoW {
            cb: std::mem::size_of::<StartupInfoExW>() as u32,
            dw_flags: STARTF_USESTDHANDLES,
            h_std_input: handles_to_inherit[0],
            h_std_output: handles_to_inherit[1],
            h_std_error: handles_to_inherit[2],
            ..StartupInfoW::default()
        },
        lp_attribute_list: attr_list,
    };

    let mut cmdline = build_command_line(&spec.program, &spec.args);
    let application = raw_tail.map(|tail| {
        cmdline.pop();
        cmdline.push(u16::from(b' '));
        cmdline.extend(tail.encode_utf16());
        cmdline.push(0);
        to_wide_null(spec.program.as_os_str())
    });
    let cwd_wide = spec.cwd.as_ref().map(|p| to_wide_null(p.as_os_str()));
    let mut env_block = if env_overrides.is_empty() {
        spec.env.as_ref().map(|vars| {
            let mut sorted: Vec<(&str, &str)> = vars
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect();
            sorted.sort_by_cached_key(|(key, _)| key.to_ascii_uppercase());
            build_env_block(
                sorted
                    .iter()
                    .map(|(key, value)| (OsStr::new(*key), OsStr::new(*value))),
            )
        })
    } else {
        let mut vars: Vec<(OsString, OsString)> = match &spec.env {
            None => std::env::vars_os().collect(),
            Some(vars) => vars
                .iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
        };
        for (key, value) in env_overrides {
            vars.retain(|(old, _)| !old.eq_ignore_ascii_case(OsStr::new(key)));
            vars.push((key.into(), value.into()));
        }
        vars.sort_by_cached_key(|(key, _)| {
            let mut key = key.clone();
            key.make_ascii_uppercase();
            key
        });
        Some(build_env_block(
            vars.iter()
                .map(|(key, value)| (key.as_os_str(), value.as_os_str())),
        ))
    };

    let mut pi = ProcessInformation::default();
    let mut flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_NO_WINDOW;
    if env_block.is_some() {
        flags |= CREATE_UNICODE_ENVIRONMENT;
    }

    authorize()?;
    let ok = unsafe {
        CreateProcessW(
            application
                .as_ref()
                .map_or(ptr::null(), |path| path.as_ptr()),
            cmdline.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1, // inherit only handles in PROC_THREAD_ATTRIBUTE_HANDLE_LIST
            flags,
            env_block
                .as_mut()
                .map_or(ptr::null_mut(), |v| v.as_mut_ptr().cast::<c_void>()),
            cwd_wide.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
            &si_ex.startup_info,
            &mut pi,
        )
    };
    // Close parent-side inheritable ends immediately after CreateProcessW.
    drop(nul_in);
    drop(out_w);
    drop(err_w);

    if ok == 0 {
        return Err(SpawnError {
            message: format!("CreateProcessW: {}", io::Error::last_os_error()),
            uncleaned: None,
        });
    }

    let h_proc = Arc::new(unsafe { OwnedHandle::from_raw_handle(pi.h_process as RawHandle) });
    let h_thread = unsafe { OwnedHandle::from_raw_handle(pi.h_thread as RawHandle) };

    // Step 1: AssignProcessToJobObject
    let assign_ok = match fault {
        SpawnFault::AssignJobFail | SpawnFault::AssignJobFailAndRollbackTimeout => false,
        _ => unsafe {
            AssignProcessToJobObject(
                h_job.as_raw_handle() as Handle,
                h_proc.as_raw_handle() as Handle,
            ) != 0
        },
    };
    if !assign_ok {
        let msg = format!("AssignProcessToJobObject: {}", io::Error::last_os_error());
        drop(h_thread);
        drop(out_r);
        drop(err_r);
        drop(h_job);
        let rollback = match fault {
            SpawnFault::AssignJobFailAndRollbackTimeout => {
                Err("simulated rollback WAIT_TIMEOUT".into())
            }
            _ => verify_terminate_windows(None, Some(&h_proc), DESCENDANT_EXIT_TIMEOUT),
        };
        return match rollback {
            Ok(()) => Err(SpawnError {
                message: msg,
                uncleaned: None,
            }),
            Err(rb_err) => Err(SpawnError {
                message: format!("{msg}; rollback incomplete: {rb_err}"),
                uncleaned: Some(ProcessTree {
                    process: Some(h_proc),
                    job: None,
                    stdout: None,
                    stderr: None,
                    clean: false,
                }),
            }),
        };
    }

    // Step 2: ResumeThread
    let resume_rc = match fault {
        SpawnFault::ResumeFail => u32::MAX,
        _ => unsafe { ResumeThread(h_thread.as_raw_handle() as Handle) },
    };
    drop(h_thread);
    if resume_rc == u32::MAX {
        let msg = format!("ResumeThread: {}", io::Error::last_os_error());
        drop(out_r);
        drop(err_r);
        let rollback = verify_terminate_windows(
            Some(h_job.as_raw_handle() as Handle),
            Some(&h_proc),
            DESCENDANT_EXIT_TIMEOUT,
        );
        return match rollback {
            Ok(()) => Err(SpawnError {
                message: msg,
                uncleaned: None,
            }),
            Err(rb_err) => Err(SpawnError {
                message: format!("{msg}; rollback incomplete: {rb_err}"),
                uncleaned: Some(ProcessTree {
                    process: Some(h_proc),
                    job: Some(Arc::new(h_job)),
                    stdout: None,
                    stderr: None,
                    clean: false,
                }),
            }),
        };
    }

    Ok(ProcessTree {
        process: Some(h_proc),
        job: Some(Arc::new(h_job)),
        stdout: Some(PipeReader {
            handle: Arc::new(out_r),
        }),
        stderr: Some(PipeReader {
            handle: Arc::new(err_r),
        }),
        clean: false,
    })
}

fn create_pipe_inheritable_write() -> Result<(OwnedHandle, OwnedHandle), SpawnError> {
    let sa = SecurityAttributes {
        length: std::mem::size_of::<SecurityAttributes>() as u32,
        security_descriptor: ptr::null_mut(),
        inherit_handle: 1,
    };
    let mut r: Handle = ptr::null_mut();
    let mut w: Handle = ptr::null_mut();
    if unsafe { CreatePipe(&mut r, &mut w, &sa, 0) } == 0 {
        return Err(SpawnError {
            message: format!("CreatePipe: {}", io::Error::last_os_error()),
            uncleaned: None,
        });
    }
    let read_h = unsafe { OwnedHandle::from_raw_handle(r as RawHandle) };
    let write_h = unsafe { OwnedHandle::from_raw_handle(w as RawHandle) };
    // Ensure read end is NOT inheritable.
    if unsafe { SetHandleInformation(read_h.as_raw_handle() as Handle, HANDLE_FLAG_INHERIT, 0) }
        == 0
    {
        return Err(SpawnError {
            message: format!("SetHandleInformation: {}", io::Error::last_os_error()),
            uncleaned: None,
        });
    }
    Ok((read_h, write_h))
}

fn open_inheritable_nul() -> Result<OwnedHandle, SpawnError> {
    let sa = SecurityAttributes {
        length: std::mem::size_of::<SecurityAttributes>() as u32,
        security_descriptor: ptr::null_mut(),
        inherit_handle: 1,
    };
    let nul = to_wide_null(OsStr::new("NUL"));
    let h = unsafe {
        CreateFileW(
            nul.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &sa,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return Err(SpawnError {
            message: format!("CreateFileW(NUL): {}", io::Error::last_os_error()),
            uncleaned: None,
        });
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(h as RawHandle) })
}

fn to_wide_null(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn build_env_block<'a>(vars: impl IntoIterator<Item = (&'a OsStr, &'a OsStr)>) -> Vec<u16> {
    let mut out = Vec::new();
    for (k, v) in vars {
        out.extend(k.encode_wide());
        out.push(u16::from(b'='));
        out.extend(v.encode_wide());
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

fn build_command_line(program: &std::path::Path, args: &[String]) -> Vec<u16> {
    let mut cmd = String::new();
    push_windows_arg(&mut cmd, &program.to_string_lossy());
    for arg in args {
        cmd.push(' ');
        push_windows_arg(&mut cmd, arg);
    }
    OsStr::new(&cmd)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn push_windows_arg(out: &mut String, arg: &str) {
    let needs_quotes = arg.is_empty() || arg.chars().any(|c| c == ' ' || c == '\t' || c == '"');
    if !needs_quotes {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(other);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn windows_spawn_fault_injection_assign_resume_and_rollback_timeout() {
        let spec = SpawnSpec {
            program: "cmd.exe".into(),
            args: vec!["/C".into(), "echo ok".into()],
            cwd: None,
            env: None,
        };

        // 1. AssignProcessToJobObject fails -> rollback confirms exit -> uncleaned: None
        let e1 = spawn_inner(&spec, SpawnFault::AssignJobFail).unwrap_err();
        assert!(e1.uncleaned.is_none());

        // 2. ResumeThread fails -> rollback confirms exit -> uncleaned: None
        let e2 = spawn_inner(&spec, SpawnFault::ResumeFail).unwrap_err();
        assert!(e2.uncleaned.is_none());

        // 3. Rollback timeout -> preserves ProcessTree ownership in uncleaned: Some(tree),
        //    local retry terminates and cleans up cleanly!
        let mut e3 = spawn_inner(&spec, SpawnFault::AssignJobFailAndRollbackTimeout).unwrap_err();
        let mut tree = e3
            .uncleaned
            .take()
            .expect("rollback timeout must preserve uncleaned ProcessTree");
        tree.terminate_and_verify_reap()
            .await
            .expect("retry cleanup on uncleaned ProcessTree must succeed");
    }
}
