//! Windows calls: the named pipe, process queries and the elevated start.
#![allow(unsafe_code)]

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::marker::PhantomData;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    GetLastError, LocalFree, ERROR_BROKEN_PIPE, ERROR_INSUFFICIENT_BUFFER, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    AccessCheck, DuplicateToken, GetFileSecurityW, GetTokenInformation, SecurityImpersonation,
    TokenUser, DACL_SECURITY_INFORMATION, GENERIC_MAPPING, GROUP_SECURITY_INFORMATION,
    OWNER_SECURITY_INFORMATION, PRIVILEGE_SET, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    TOKEN_DUPLICATE, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeServerProcessId, WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessId, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};

/// Buffer size of each pipe direction.
const PIPE_BUFFER: u32 = 64 * 1024;

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

fn from_wide_nul(ptr: *const u16) -> OsString {
    // SAFETY: callers pass a NUL-terminated string from Windows.
    unsafe {
        let mut len = 0;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        OsString::from_wide(std::slice::from_raw_parts(ptr, len))
    }
}

fn read_handle(handle: HANDLE, buf: &mut [u8]) -> io::Result<usize> {
    let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    let mut read = 0u32;
    // SAFETY: `buf` is writable for `len` bytes; synchronous I/O.
    let ok = unsafe { ReadFile(handle, buf.as_mut_ptr(), len, &mut read, null_mut()) };
    if ok == 0 {
        // SAFETY: no preconditions.
        if unsafe { GetLastError() } == ERROR_BROKEN_PIPE {
            return Ok(0);
        }
        return Err(io::Error::last_os_error());
    }
    Ok(read as usize)
}

fn write_handle(handle: HANDLE, buf: &[u8]) -> io::Result<usize> {
    let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    let mut written = 0u32;
    // SAFETY: `buf` is readable for `len` bytes; synchronous I/O.
    let ok = unsafe { WriteFile(handle, buf.as_ptr(), len, &mut written, null_mut()) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(written as usize)
}

/// The helper's end of the pipe: one instance, reused for every client.
pub struct PipeServer {
    handle: OwnedHandle,
}

impl PipeServer {
    /// Creates the pipe `name` with the security descriptor `sddl`.
    ///
    /// - `FILE_FLAG_FIRST_PIPE_INSTANCE`: fails if any process already
    ///   created a pipe with this name, so nobody can sit on it first.
    /// - At most one instance: nobody can add a second server end later
    ///   (read-write access to a pipe would otherwise allow that).
    /// - `PIPE_REJECT_REMOTE_CLIENTS`: only processes on this computer.
    pub fn create(name: &str, sddl: &str) -> io::Result<Self> {
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let sddl = wide(OsStr::new(sddl));
        // SAFETY: `sddl` is NUL-terminated; `descriptor` receives a
        // LocalAlloc'ed descriptor that is freed below.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let name = wide(OsStr::new(name));
        // SAFETY: `name` is NUL-terminated and `attributes` points to a
        // valid descriptor for the duration of the call.
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BUFFER,
                PIPE_BUFFER,
                0,
                &attributes,
            )
        };
        let error = io::Error::last_os_error();
        // SAFETY: allocated by ConvertStringSecurityDescriptor...W.
        unsafe { LocalFree(descriptor) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(error);
        }
        // SAFETY: a fresh handle we own.
        Ok(PipeServer {
            handle: unsafe { OwnedHandle::from_raw_handle(handle) },
        })
    }

    fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle() as HANDLE
    }

    /// Waits for the next client. The connection is closed when the
    /// returned value is dropped.
    pub fn accept(&self) -> io::Result<Connection<'_>> {
        // SAFETY: synchronous call on our pipe handle.
        let ok = unsafe { ConnectNamedPipe(self.raw(), null_mut()) };
        // SAFETY: no preconditions.
        if ok == 0 && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
            let err = io::Error::last_os_error();
            // A client that came and went leaves the pipe needing a
            // disconnect before the next connect.
            // SAFETY: our pipe handle.
            unsafe { DisconnectNamedPipe(self.raw()) };
            return Err(err);
        }
        Ok(Connection {
            handle: self.raw(),
            _server: PhantomData,
        })
    }
}

/// A connected client, on the helper's side.
pub struct Connection<'a> {
    handle: HANDLE,
    _server: PhantomData<&'a PipeServer>,
}

impl Connection<'_> {
    /// Process id of the client.
    pub fn client_pid(&self) -> io::Result<u32> {
        let mut pid = 0u32;
        // SAFETY: connected pipe handle and a live out-pointer.
        if unsafe { GetNamedPipeClientProcessId(self.handle, &mut pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pid)
    }
}

impl Read for Connection<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        read_handle(self.handle, buf)
    }
}

impl Write for Connection<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        write_handle(self.handle, buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        // SAFETY: our pipe handle. Let the client read everything, then
        // free the instance for the next client.
        unsafe {
            FlushFileBuffers(self.handle);
            DisconnectNamedPipe(self.handle);
        }
    }
}

/// The app's end of the pipe.
pub struct PipeClient {
    handle: OwnedHandle,
}

impl PipeClient {
    /// Opens the pipe. Fails with `ERROR_FILE_NOT_FOUND` while the helper
    /// has not created it yet and `ERROR_PIPE_BUSY` while it serves
    /// another client. The helper may only identify the app, not act as it
    /// (`SECURITY_IDENTIFICATION`).
    pub fn connect(name: &str) -> io::Result<Self> {
        let name = wide(OsStr::new(name));
        // SAFETY: `name` is NUL-terminated.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh handle we own.
        Ok(PipeClient {
            handle: unsafe { OwnedHandle::from_raw_handle(handle) },
        })
    }

    /// Like [`PipeClient::connect`], but waits up to `timeout` while the
    /// helper is busy with another client (or between two clients).
    pub fn connect_waiting(name: &str, timeout: Duration) -> io::Result<Self> {
        let deadline = Instant::now() + timeout;
        let wide_name = wide(OsStr::new(name));
        loop {
            match PipeClient::connect(name) {
                Err(e)
                    if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                        && Instant::now() < deadline =>
                {
                    // SAFETY: `wide_name` is NUL-terminated.
                    unsafe { WaitNamedPipeW(wide_name.as_ptr(), 200) };
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => return other,
            }
        }
    }

    fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle() as HANDLE
    }

    /// Process id of the program that created the pipe.
    pub fn server_pid(&self) -> io::Result<u32> {
        let mut pid = 0u32;
        // SAFETY: connected pipe handle and a live out-pointer.
        if unsafe { GetNamedPipeServerProcessId(self.raw(), &mut pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(pid)
    }
}

impl Read for PipeClient {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        read_handle(self.raw(), buf)
    }
}

impl Write for PipeClient {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        write_handle(self.raw(), buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Full path of the program running as process `pid`.
pub fn process_image(pid: u32) -> io::Result<PathBuf> {
    // SAFETY: plain call; the handle is owned below.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh handle we own.
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut buf = vec![0u16; 32 * 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is writable for `len` elements; 0 = Win32 path format.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle() as HANDLE,
            0,
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(len as usize);
    Ok(OsString::from_wide(&buf).into())
}

/// Terminal Services session of process `pid`.
pub fn session_of(pid: u32) -> io::Result<u32> {
    let mut session = 0u32;
    // SAFETY: live out-pointer.
    if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(session)
}

/// This process's id.
pub fn current_pid() -> u32 {
    // SAFETY: no preconditions.
    unsafe { GetCurrentProcessId() }
}

/// The SID of the account this process runs as, e.g. `S-1-5-21-...`.
pub fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the pseudo handle needs no closing; `token` receives a
    // handle that is owned below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh handle we own.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let raw = token.as_raw_handle() as HANDLE;
    let mut len = 0u32;
    // SAFETY: asks for the size only.
    unsafe { GetTokenInformation(raw, TokenUser, null_mut(), 0, &mut len) };
    // SAFETY: no preconditions.
    if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER || len == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 elements keep the buffer aligned for TOKEN_USER.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` is writable for at least `len` bytes.
    if unsafe { GetTokenInformation(raw, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: filled in by GetTokenInformation(TokenUser).
    let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let mut text: *mut u16 = null_mut();
    // SAFETY: the SID points into `buf`; `text` receives a LocalAlloc'ed
    // string that is freed below.
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let sid = from_wide_nul(text);
    // SAFETY: allocated by ConvertSidToStringSidW.
    unsafe { LocalFree(text.cast()) };
    sid.into_string()
        .map_err(|_| io::Error::other("the SID is not valid text"))
}

/// A process started by [`launch_elevated`].
pub struct Launched {
    pub process: OwnedHandle,
    pub pid: u32,
}

impl Launched {
    /// Whether the process has ended.
    pub fn has_exited(&self) -> bool {
        // SAFETY: our process handle; a zero timeout only polls.
        unsafe { WaitForSingleObject(self.process.as_raw_handle() as HANDLE, 0) == WAIT_OBJECT_0 }
    }
}

/// Starts `exe` with administrator rights: Windows shows the UAC prompt.
/// Fails with `ERROR_CANCELLED` (1223) when the user declines. `dir` is the
/// new process's working directory.
pub fn launch_elevated(exe: &Path, params: &str, dir: &Path) -> io::Result<Launched> {
    let verb = wide(OsStr::new("runas"));
    let file = wide(exe.as_os_str());
    let params = wide(OsStr::new(params));
    let dir = wide(dir.as_os_str());
    // SAFETY: all-zero is a valid SHELLEXECUTEINFOW.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.lpDirectory = dir.as_ptr();
    // SW_HIDE: the helper has no window anyway.
    info.nShow = 0;
    // SAFETY: the strings live until the call returns.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.hProcess.is_null() {
        return Err(io::Error::other(
            "Windows did not return the helper process",
        ));
    }
    // SAFETY: SEE_MASK_NOCLOSEPROCESS hands us the process handle.
    let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
    // SAFETY: a live process handle.
    let pid = unsafe { GetProcessId(process.as_raw_handle() as HANDLE) };
    Ok(Launched { process, pid })
}

/// Makes the elevated helper load DLLs it loads at run time (`LoadLibrary`)
/// only from System32, never from its own (possibly user-writable) folder
/// or the current directory. DLLs the exe imports are loaded before `main`
/// and are restricted by the `/DEPENDENTLOADFLAG` link option instead.
pub fn restrict_dll_search() {
    // SAFETY: no preconditions.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

/// Access rights that let someone replace what a program file contains or
/// what a folder holds: write or append data (in a folder: add a file or
/// subfolder), delete a child, delete, change the permissions or the owner.
const CHANGE_RIGHTS: u32 = 0x0002 | 0x0004 | 0x0040 | 0x0001_0000 | 0x0004_0000 | 0x0008_0000;
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
/// FILE_GENERIC_READ / _WRITE / _EXECUTE and FILE_ALL_ACCESS.
const FILE_MAPPING: GENERIC_MAPPING = GENERIC_MAPPING {
    GenericRead: 0x0012_0089,
    GenericWrite: 0x0012_0116,
    GenericExecute: 0x0012_00A0,
    GenericAll: 0x001F_01FF,
};

/// Whether this process, with the rights it has right now, could change
/// the file or folder at `path` (see [`CHANGE_RIGHTS`]). Asks Windows
/// (`AccessCheck`) with this process's own token, so for a diskmate
/// running without administrator rights `false` means only administrators
/// (or SYSTEM, TrustedInstaller) can change it.
pub fn may_change(path: &Path) -> io::Result<bool> {
    let name = wide(path.as_os_str());
    let info = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut len = 0u32;
    // SAFETY: asks for the size only.
    unsafe { GetFileSecurityW(name.as_ptr(), info, null_mut(), 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 elements keep the buffer aligned for SECURITY_DESCRIPTOR.
    let mut descriptor = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `descriptor` is writable for at least `len` bytes.
    if unsafe {
        GetFileSecurityW(
            name.as_ptr(),
            info,
            descriptor.as_mut_ptr().cast(),
            len,
            &mut len,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    let mut process_token: HANDLE = null_mut();
    // SAFETY: the pseudo handle needs no closing; the token is owned below.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY,
            &mut process_token,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh handle we own.
    let process_token = unsafe { OwnedHandle::from_raw_handle(process_token) };
    // AccessCheck wants an impersonation token.
    let mut token: HANDLE = null_mut();
    // SAFETY: a live token handle; the copy is owned below.
    if unsafe {
        DuplicateToken(
            process_token.as_raw_handle() as HANDLE,
            SecurityImpersonation,
            &mut token,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh handle we own.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };

    // SAFETY: all-zero is a valid PRIVILEGE_SET.
    let mut privileges: PRIVILEGE_SET = unsafe { std::mem::zeroed() };
    let mut privileges_len = std::mem::size_of::<PRIVILEGE_SET>() as u32;
    let mut granted = 0u32;
    let mut status = 0;
    // SAFETY: the descriptor comes from GetFileSecurityW and lives in
    // `descriptor`; every out pointer is valid.
    if unsafe {
        AccessCheck(
            descriptor.as_mut_ptr().cast(),
            token.as_raw_handle() as HANDLE,
            MAXIMUM_ALLOWED,
            &FILE_MAPPING,
            &mut privileges,
            &mut privileges_len,
            &mut granted,
            &mut status,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(status != 0 && granted & CHANGE_RIGHTS != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caller::{pipe_name, pipe_sddl};
    use windows_sys::Win32::Security::SetFileSecurityW;

    #[test]
    fn a_folder_of_our_own_can_be_changed() {
        let dir = tempfile::tempdir().unwrap();
        assert!(may_change(dir.path()).unwrap());
        let file = dir.path().join("program.exe");
        std::fs::write(&file, b"x").unwrap();
        assert!(may_change(&file).unwrap());
    }

    #[test]
    fn a_read_only_folder_cannot_be_changed() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("locked");
        std::fs::create_dir(&dir).unwrap();
        // Everyone may read, nobody may write. The OWNER RIGHTS entry takes
        // away the owner's implicit right to change the permissions.
        let sddl = wide(OsStr::new("D:P(A;;FR;;;WD)(A;;FR;;;OW)"));
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `sd` receives a LocalAlloc'ed descriptor, freed below.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            )
        };
        assert_ne!(ok, 0, "{}", io::Error::last_os_error());
        let name = wide(dir.as_os_str());
        // SAFETY: a valid path and descriptor.
        let ok = unsafe { SetFileSecurityW(name.as_ptr(), DACL_SECURITY_INFORMATION, sd) };
        let err = io::Error::last_os_error();
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(sd) };
        assert_ne!(ok, 0, "{err}");

        assert!(!may_change(&dir).unwrap());
        // The parent folder still lets us delete it.
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn a_missing_path_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(may_change(&dir.path().join("missing")).is_err());
    }

    fn unique_name() -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        pipe_name(current_pid(), nanos)
    }

    #[test]
    fn current_user_has_a_sid() {
        let sid = current_user_sid().unwrap();
        assert!(crate::caller::valid_sid(&sid), "{sid}");
    }

    #[test]
    fn this_process_is_found() {
        let image = process_image(current_pid()).unwrap();
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            image.file_name().unwrap().to_string_lossy().to_lowercase(),
            exe.file_name().unwrap().to_string_lossy().to_lowercase()
        );
        session_of(current_pid()).unwrap();
    }

    #[test]
    fn pipe_round_trip_and_peer_ids() {
        let name = unique_name();
        let sddl = pipe_sddl(&current_user_sid().unwrap()).unwrap();
        let server = PipeServer::create(&name, &sddl).unwrap();
        // Nobody can create the same pipe a second time.
        assert!(PipeServer::create(&name, &sddl).is_err());

        let client_name = name.clone();
        let client = std::thread::spawn(move || {
            let mut client =
                PipeClient::connect_waiting(&client_name, Duration::from_secs(10)).unwrap();
            assert_eq!(client.server_pid().unwrap(), current_pid());
            client.write_all(b"ping").unwrap();
            let mut answer = [0u8; 4];
            client.read_exact(&mut answer).unwrap();
            assert_eq!(&answer, b"pong");
        });
        {
            let mut conn = server.accept().unwrap();
            assert_eq!(conn.client_pid().unwrap(), current_pid());
            let mut buf = [0u8; 4];
            conn.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"ping");
            conn.write_all(b"pong").unwrap();
        }
        client.join().unwrap();

        // The same instance serves the next client.
        let client_name = name.clone();
        let client = std::thread::spawn(move || {
            let mut client =
                PipeClient::connect_waiting(&client_name, Duration::from_secs(10)).unwrap();
            client.write_all(b"x").unwrap();
        });
        let mut conn = server.accept().unwrap();
        let mut buf = [0u8; 1];
        conn.read_exact(&mut buf).unwrap();
        client.join().unwrap();
    }

    #[test]
    fn a_missing_pipe_is_not_found() {
        let err = PipeClient::connect(&unique_name()).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }
}
