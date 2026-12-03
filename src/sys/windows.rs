//! Windows: a gated command runs in a Windows job (below-normal priority, a hard CPU ceiling, a memory ceiling
//! for everything it starts together, and all of it killed when fgate ends, so no compiler is left running
//! alone). Slots are byte-range file locks; the terminal is the Windows console.

use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, SYSTEMTIME};
use windows_sys::Win32::Storage::FileSystem::{
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, UnlockFileEx,
};
use windows_sys::Win32::System::Console::{
    CONSOLE_SCREEN_BUFFER_INFO, ENABLE_EXTENDED_FLAGS, ENABLE_INSERT_MODE, ENABLE_MOUSE_INPUT,
    ENABLE_PROCESSED_INPUT, ENABLE_QUICK_EDIT_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
    ENABLE_WINDOW_INPUT, GetConsoleMode, GetConsoleScreenBufferInfo, GetStdHandle, INPUT_RECORD,
    KEY_EVENT, MOUSE_EVENT, ReadConsoleInputW, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    SetConsoleCtrlHandler, SetConsoleMode, WINDOW_BUFFER_SIZE_EVENT,
};
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PRIORITY_CLASS,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, JobObjectCpuRateControlInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
};
use windows_sys::Win32::System::SystemInformation::{
    GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetCurrentProcessId, GetSystemTimes,
    OpenProcess, PROCESS_TERMINATE, TerminateProcess,
};

use super::Usage;
use crate::watch::input::{Event, Key};

pub struct Job(HANDLE);

// SAFETY: a job handle is a kernel handle; any thread may query it.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

/// `JOBOBJECT_MEMORY_USAGE_INFORMATION`, which windows-sys does not list.
#[repr(C)]
#[derive(Default)]
struct MemoryUsage {
    job_memory: u64,
    peak_job_memory_used: u64,
}
const JOB_OBJECT_MEMORY_USAGE_INFORMATION: i32 = 28;

impl Job {
    /// The command to run and the job it runs in, or why it runs without one. fgate itself joins the job, and
    /// everything it starts from then on joins too. `low` runs it below normal priority, as every gated command
    /// but a solo run.
    pub fn prepare(
        program: &str,
        args: &[String],
        cpu_percent: u32,
        mem_bytes: u64,
        low: bool,
    ) -> (Command, Option<Job>, Option<String>) {
        let mut command = Command::new(self::program(program));
        command.args(args);
        match Job::contain(cpu_percent, mem_bytes, low) {
            Ok(job) => (command, Some(job), None),
            Err(e) => (
                command,
                None,
                Some(format!("running without CPU and memory ceilings ({e})")),
            ),
        }
    }

    /// The command has started (it joined the job by itself).
    pub fn started(&self, _child: &Child) {}

    /// The command has ended. What it left running ends when fgate does and the job closes.
    pub fn finish(&self) {}

    /// Whether the memory ceiling stopped the command. A Windows job refuses memory past its ceiling instead of
    /// ending a process, and its peak shows that.
    pub fn hit_ceiling(&self, _code: i32) -> bool {
        false
    }

    fn contain(cpu_percent: u32, mem_bytes: u64, low: bool) -> Result<Job, String> {
        // SAFETY: plain Win32 calls on a handle owned here; the structs are plain data, sized as the API expects.
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(last_error("CreateJobObject"));
            }
            let job = Job(handle);

            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if low {
                limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PRIORITY_CLASS;
                limits.BasicLimitInformation.PriorityClass = BELOW_NORMAL_PRIORITY_CLASS;
            }
            if mem_bytes > 0 {
                limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                limits.JobMemoryLimit = mem_bytes as usize;
            }
            if SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                return Err(last_error("job limits"));
            }

            if cpu_percent > 0 && cpu_percent < 100 {
                let mut cpu: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION = std::mem::zeroed();
                cpu.ControlFlags =
                    JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
                // In hundredths of a percent of all threads.
                cpu.Anonymous.CpuRate = cpu_percent * 100;
                if SetInformationJobObject(
                    handle,
                    JobObjectCpuRateControlInformation,
                    (&raw const cpu).cast(),
                    size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
                ) == 0
                {
                    eprintln!("fgate: no CPU ceiling ({})", last_error("CPU rate"));
                }
            }

            if AssignProcessToJobObject(handle, GetCurrentProcess()) == 0 {
                return Err(last_error("joining the job"));
            }
            Ok(job)
        }
    }

    /// The most memory the job's processes held together at once, in bytes.
    pub fn peak_memory(&self) -> u64 {
        // SAFETY: as in contain.
        unsafe {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            let ok = QueryInformationJobObject(
                self.0,
                JobObjectExtendedLimitInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                std::ptr::null_mut(),
            );
            if ok == 0 {
                0
            } else {
                info.PeakJobMemoryUsed as u64
            }
        }
    }
}

impl Job {
    /// Memory, CPU time and processes, as they stand now.
    pub fn usage(&self) -> Usage {
        // SAFETY: as in contain; each struct is sized as its class expects.
        unsafe {
            let mut basic: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
            let mut usage = Usage {
                peak: self.peak_memory(),
                ..Usage::default()
            };
            if QueryInformationJobObject(
                self.0,
                JobObjectBasicAccountingInformation,
                (&raw mut basic).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            ) != 0
            {
                usage.cpu = (basic.TotalUserTime + basic.TotalKernelTime).max(0) as u64;
                usage.processes = basic.ActiveProcesses;
            }
            let mut memory = MemoryUsage::default();
            if QueryInformationJobObject(
                self.0,
                JOB_OBJECT_MEMORY_USAGE_INFORMATION,
                (&raw mut memory).cast(),
                size_of::<MemoryUsage>() as u32,
                std::ptr::null_mut(),
            ) != 0
            {
                usage.memory = memory.job_memory;
            }
            usage
        }
    }
}

/// `JOBOBJECT_BASIC_PROCESS_ID_LIST` with room for more than the one process id windows-sys gives it.
#[repr(C)]
struct ProcessIds {
    assigned: u32,
    listed: u32,
    ids: [usize; 1024],
}

impl Job {
    /// Ends the command and everything it started, but not fgate, which is in the job too and goes on to record
    /// the run: every other process of the job is ended, again and again until none is left (one may have started
    /// another in between).
    pub fn end(&self) {
        // SAFETY: the list is plain data, sized as the call is told; each process handle is opened and closed here.
        unsafe {
            let me = GetCurrentProcessId();
            for _ in 0..50 {
                let mut list: ProcessIds = std::mem::zeroed();
                // With more processes than fit it fails, and still lists those that do.
                QueryInformationJobObject(
                    self.0,
                    JobObjectBasicProcessIdList,
                    (&raw mut list).cast(),
                    size_of::<ProcessIds>() as u32,
                    std::ptr::null_mut(),
                );
                let listed = (list.listed as usize).min(list.ids.len());
                let others = list.ids[..listed].iter().filter(|&&id| id as u32 != me);
                let mut any = false;
                for &id in others {
                    any = true;
                    let process = OpenProcess(PROCESS_TERMINATE, 0, id as u32);
                    if !process.is_null() {
                        TerminateProcess(process, 1);
                        CloseHandle(process);
                    }
                }
                if !any {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle is ours. Closing it kills whatever is still in the job.
        unsafe { CloseHandle(self.0) };
    }
}

/// The hour of the local clock, 0–23.
pub fn local_hour() -> u32 {
    // SAFETY: plain data filled in by the call.
    unsafe {
        let mut now: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut now);
        now.wHour as u32
    }
}

/// The machine's memory: (total, free), in bytes.
pub fn memory() -> (u64, u64) {
    // SAFETY: plain data, dwLength set as the API requires.
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut status) == 0 {
            return (0, u64::MAX);
        }
        (status.ullTotalPhys, status.ullAvailPhys)
    }
}

/// The machine's CPU time so far: (busy, all), in 100 ns units summed over every thread.
pub fn cpu_times() -> (u64, u64) {
    let join = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
    // SAFETY: plain data filled in by the call.
    unsafe {
        let (mut idle, mut kernel, mut user): (FILETIME, FILETIME, FILETIME) = std::mem::zeroed();
        if GetSystemTimes(&mut idle, &mut kernel, &mut user) == 0 {
            return (0, 0);
        }
        // Kernel time includes idle time.
        let all = join(kernel) + join(user);
        (all.saturating_sub(join(idle)), all)
    }
}

/// The local clock: (hour, minute, second).
pub fn local_time() -> (u32, u32, u32) {
    // SAFETY: plain data filled in by the call.
    unsafe {
        let mut now: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut now);
        (now.wHour as u32, now.wMinute as u32, now.wSecond as u32)
    }
}

/// Why commands run without memory and CPU ceilings here, if they do: on Windows they always have them.
pub fn ceilings() -> Option<String> {
    None
}

/// Windows has no broken-pipe signal; nothing to do.
pub fn quiet_broken_pipe() {}

/// The program to start for `name`, found as a shell finds it. Rust looks only for `name` and `name.exe`, so
/// `npm`, `npx`, `ng` and `tauri`, which are `.cmd` files here, would not be found. So a bare name is looked up in
/// each PATH folder with the extensions PATHEXT lists, as PowerShell does; Rust starts a `.cmd` or `.bat` through
/// cmd.exe. A name with a folder, or one not found, is left as it is.
pub fn program(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let pathext = std::env::var("PATHEXT").unwrap_or_default();
    find(name, &path, &pathext).unwrap_or_else(|| PathBuf::from(name))
}

/// The extensions a process can be started from directly (a `.vbs` or `.ps1` on PATHEXT cannot).
const STARTABLE: [&str; 4] = ["com", "exe", "bat", "cmd"];

fn find(name: &str, path: &std::ffi::OsStr, pathext: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\', ':']) {
        return None;
    }
    let startable = |ext: &str| STARTABLE.iter().any(|s| s.eq_ignore_ascii_case(ext));
    let given = std::path::Path::new(name)
        .extension()
        .is_some_and(|e| startable(&e.to_string_lossy()));
    let mut exts: Vec<String> = pathext
        .split(';')
        .filter_map(|e| e.strip_prefix('.'))
        .filter(|e| startable(e))
        .map(str::to_lowercase)
        .collect();
    if exts.is_empty() {
        exts = STARTABLE.map(String::from).into();
    }
    // Folder by folder, as the shell does: the first folder with any match wins. An empty entry (`;;`, or the
    // trailing `;` many PATHs have) would mean the current folder, which neither PowerShell nor Rust searches.
    std::env::split_paths(path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .find_map(|dir| {
            if given {
                Some(dir.join(name)).filter(|p| p.is_file())
            } else {
                exts.iter()
                    .map(|ext| dir.join(format!("{name}.{ext}")))
                    .find(|p| p.is_file())
            }
        })
}

/// Windows keeps per-user program data under %LOCALAPPDATA%.
pub(super) fn default_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// The byte a slot or ticket lock sits on: far past anything ever written, because Windows locks keep others from
/// reading the locked range, and the text must stay readable.
const LOCK_AT_HIGH: u32 = 0x4000_0000;

fn overlapped() -> OVERLAPPED {
    // SAFETY: OVERLAPPED is plain data; all zero is its empty value.
    let mut o: OVERLAPPED = unsafe { std::mem::zeroed() };
    o.Anonymous.Anonymous.OffsetHigh = LOCK_AT_HIGH;
    o
}

/// Takes the file's lock if nobody holds it. Windows drops it when the process ends, however it ends.
pub fn try_lock(file: &File) -> bool {
    let mut o = overlapped();
    let flags = LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY;
    // SAFETY: a live handle and a valid OVERLAPPED; the call does not block.
    unsafe { LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &mut o) != 0 }
}

pub fn unlock(file: &File) {
    let mut o = overlapped();
    // SAFETY: as in try_lock.
    unsafe { UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut o) };
}

unsafe extern "system" fn on_ctrl(_: u32) -> i32 {
    super::QUIT.store(true, Ordering::SeqCst);
    1
}

/// Readies the console for `fgate watch`: escape sequences on, and Ctrl+C or closing sets `QUIT`.
pub fn catch_quit() {
    // SAFETY: plain console calls on this process's own output handle.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        if GetConsoleMode(out, &mut mode) != 0 {
            SetConsoleMode(out, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
        SetConsoleCtrlHandler(Some(on_ctrl), 1);
    }
}

/// The console's keyboard and mouse for `fgate watch`: keys come one by one, not line by line, and the mouse's
/// clicks and wheel come as events too. Dropping it gives the console back as it was.
pub struct Terminal {
    input: HANDLE,
    saved: u32,
    pub events: std::sync::mpsc::Receiver<Event>,
}

/// The console's handle, for the thread that reads from it.
struct Input(HANDLE);

// SAFETY: a console handle is a kernel handle; any thread may read from it.
unsafe impl Send for Input {}

/// Keys and the mouse without the mouse: Ctrl+C stays a signal, and the window changing its size is told.
const KEYS_MODE: u32 = ENABLE_EXTENDED_FLAGS | ENABLE_WINDOW_INPUT | ENABLE_PROCESSED_INPUT;

impl Terminal {
    /// None when fgate's input is not a console (a pipe, a file): `fgate watch` then only shows.
    pub fn open() -> Option<Terminal> {
        // SAFETY: plain console calls on this process's own input handle.
        let (input, saved) = unsafe {
            let input = GetStdHandle(STD_INPUT_HANDLE);
            let mut saved = 0;
            if GetConsoleMode(input, &mut saved) == 0 {
                return None;
            }
            // Extended flags without quick edit: the console would keep the mouse for selecting text.
            if SetConsoleMode(input, KEYS_MODE | ENABLE_MOUSE_INPUT) == 0 {
                return None;
            }
            (input, saved)
        };
        let (send, events) = std::sync::mpsc::channel();
        let from = Input(input);
        std::thread::spawn(move || read_console(from, send));
        Some(Terminal {
            input,
            saved,
            events,
        })
    }

    /// Takes the mouse, or gives it back to the terminal (to select text with).
    pub fn mouse(&self, on: bool) {
        let mode = if on {
            KEYS_MODE | ENABLE_MOUSE_INPUT
        } else {
            KEYS_MODE | ENABLE_QUICK_EDIT_MODE
        };
        // SAFETY: as in open.
        unsafe { SetConsoleMode(self.input, mode) };
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // A console only says whether quick edit is on once someone has set its extended flags. When nobody had,
        // it is as Windows starts it: quick edit and insert on.
        let mode = if self.saved & ENABLE_EXTENDED_FLAGS == 0 {
            self.saved | ENABLE_EXTENDED_FLAGS | ENABLE_QUICK_EDIT_MODE | ENABLE_INSERT_MODE
        } else {
            self.saved
        };
        // SAFETY: as in open.
        unsafe { SetConsoleMode(self.input, mode) };
    }
}

/// Reads the console's records and passes on what they mean, until nobody listens any more.
fn read_console(input: Input, send: std::sync::mpsc::Sender<Event>) {
    let mut left_down = false;
    loop {
        // SAFETY: INPUT_RECORD is plain data; the call fills at most as many as the buffer holds.
        let mut records: [INPUT_RECORD; 32] = unsafe { std::mem::zeroed() };
        let mut n = 0;
        // SAFETY: a live handle and a buffer of the length given.
        if unsafe { ReadConsoleInputW(input.0, records.as_mut_ptr(), 32, &mut n) } == 0 {
            return;
        }
        for record in &records[..n as usize] {
            for event in events_of(record, &mut left_down) {
                if send.send(event).is_err() {
                    return;
                }
            }
        }
    }
}

/// The virtual keys `fgate watch` knows (`VK_*`, which windows-sys keeps behind another feature).
mod vk {
    pub const BACK: u16 = 0x08;
    pub const TAB: u16 = 0x09;
    pub const RETURN: u16 = 0x0D;
    pub const ESCAPE: u16 = 0x1B;
    pub const PRIOR: u16 = 0x21;
    pub const NEXT: u16 = 0x22;
    pub const END: u16 = 0x23;
    pub const HOME: u16 = 0x24;
    pub const LEFT: u16 = 0x25;
    pub const UP: u16 = 0x26;
    pub const RIGHT: u16 = 0x27;
    pub const DOWN: u16 = 0x28;
    pub const DELETE: u16 = 0x2E;
}

/// `dwControlKeyState`: Shift, and either Ctrl or Alt.
const SHIFT: u32 = 0x0010;
const CTRL_OR_ALT: u32 = 0x0001 | 0x0002 | 0x0004 | 0x0008;
/// `dwEventFlags` of a mouse record.
const MOUSE_MOVED: u32 = 0x0001;
const DOUBLE_CLICK: u32 = 0x0002;
const MOUSE_WHEELED: u32 = 0x0004;
const LEFT_BUTTON: u32 = 0x0001;

/// What one console record means: a key going down (as often as it repeats), the left button going down, the
/// wheel, or the window's new size. `left_down` remembers the left button between records.
fn events_of(record: &INPUT_RECORD, left_down: &mut bool) -> Vec<Event> {
    match record.EventType as u32 {
        KEY_EVENT => {
            // SAFETY: the record's type says which part of the union is filled.
            let key = unsafe { record.Event.KeyEvent };
            if key.bKeyDown == 0 {
                return Vec::new();
            }
            // SAFETY: both parts of the union are plain numbers.
            let c = unsafe { key.uChar.UnicodeChar };
            let shift = key.dwControlKeyState & SHIFT != 0;
            let k = match key.wVirtualKeyCode {
                vk::UP => Key::Up,
                vk::DOWN => Key::Down,
                vk::LEFT => Key::Left,
                vk::RIGHT => Key::Right,
                vk::RETURN => Key::Enter,
                vk::ESCAPE => Key::Esc,
                vk::BACK => Key::Backspace,
                vk::TAB if shift => Key::BackTab,
                vk::TAB => Key::Tab,
                vk::PRIOR => Key::PageUp,
                vk::NEXT => Key::PageDown,
                vk::HOME => Key::Home,
                vk::END => Key::End,
                vk::DELETE => Key::Delete,
                _ => match char::from_u32(c as u32) {
                    // AltGr, which types characters such as `@` and `/` on some keyboards, says Ctrl and Alt.
                    Some(c) if !c.is_control() => Key::Char(c),
                    _ => return Vec::new(),
                },
            };
            // Ctrl or Alt with a key that is no character is not that key.
            if !matches!(k, Key::Char(_)) && key.dwControlKeyState & CTRL_OR_ALT != 0 {
                return Vec::new();
            }
            vec![Event::Key(k); key.wRepeatCount.max(1) as usize]
        }
        MOUSE_EVENT => {
            // SAFETY: as above.
            let mouse = unsafe { record.Event.MouseEvent };
            let at = mouse.dwMousePosition;
            let (x, y) = (at.X.max(0) as usize, at.Y.max(0) as usize);
            let left = mouse.dwButtonState & LEFT_BUTTON != 0;
            match mouse.dwEventFlags {
                MOUSE_WHEELED => {
                    // The turn is the high half of the button state, signed: away from the user is up.
                    let up = (mouse.dwButtonState >> 16) as i16 > 0;
                    vec![Event::Wheel { x, y, up }]
                }
                0 | DOUBLE_CLICK => {
                    let pressed = left && (!*left_down || mouse.dwEventFlags == DOUBLE_CLICK);
                    *left_down = left;
                    if pressed {
                        vec![Event::Click { x, y }]
                    } else {
                        Vec::new()
                    }
                }
                flags if flags & MOUSE_MOVED != 0 => {
                    *left_down = left;
                    Vec::new()
                }
                _ => Vec::new(),
            }
        }
        WINDOW_BUFFER_SIZE_EVENT => vec![Event::Resize],
        _ => Vec::new(),
    }
}

/// The console window's (columns, rows).
pub fn console_size() -> (usize, usize) {
    // SAFETY: plain data filled in by the call.
    unsafe {
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        if GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) == 0 {
            return super::fallback_size();
        }
        let w = info.srWindow;
        (
            (w.Right - w.Left + 1).max(1) as usize,
            (w.Bottom - w.Top + 1).max(1) as usize,
        )
    }
}

fn last_error(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fgate-win-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_bare_name_is_found_with_the_extensions_a_shell_tries() {
        let root = temp("find");
        let (first, second) = (root.join("first"), root.join("second"));
        for d in [&first, &second] {
            std::fs::create_dir_all(d).unwrap();
        }
        for file in [
            first.join("tool.cmd"),
            first.join("script.ps1"),
            second.join("tool.exe"),
            second.join("other.bat"),
        ] {
            std::fs::write(file, "").unwrap();
        }
        let path = std::env::join_paths([&root.join("missing"), &first, &second]).unwrap();
        let pathext = ".COM;.EXE;.BAT;.CMD;.VBS;.PS1";
        // The first folder with a match wins, whatever the extension.
        assert_eq!(find("tool", &path, pathext), Some(first.join("tool.cmd")));
        assert_eq!(
            find("other", &path, pathext),
            Some(second.join("other.bat"))
        );
        assert_eq!(
            find("tool.exe", &path, pathext),
            Some(second.join("tool.exe"))
        );
        // Without PATHEXT, the extensions a process can be started from.
        assert_eq!(find("tool", &path, ""), Some(first.join("tool.cmd")));
        // Not something a process can be started from, not there, or with a folder: left to Rust.
        assert_eq!(find("script", &path, pathext), None);
        assert_eq!(find("missing", &path, pathext), None);
        let named = first.join("tool.cmd").to_string_lossy().into_owned();
        assert_eq!(find(&named, &path, pathext), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_cmd_file_runs_with_its_arguments_and_exit_code() {
        let root = temp("cmd");
        std::fs::write(root.join("say.cmd"), "@echo %~1 %~2\r\n@exit /b 3\r\n").unwrap();
        let program = find("say", root.as_os_str(), ".EXE;.CMD").unwrap();
        let args = ["hello there".to_string(), "world".to_string()];
        // Not through Job::prepare: that puts this test process in the job, which ends it when the job closes.
        let output = Command::new(program).args(&args).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "hello there world"
        );
        assert_eq!(output.status.code(), Some(3));
        let _ = std::fs::remove_dir_all(&root);
    }
}
