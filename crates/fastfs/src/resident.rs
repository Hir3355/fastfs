//! Local-only, user/logon-scoped IPC. One request per connection, executed
//! serially so that cwd and traversal caches always refer to the right request.
use crate::{cli::Output, dispatch, wire::Emitter};
use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::Path,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{Pipes::*, Threading::*},
};

const LIMIT: usize = 1024 * 1024;
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}
struct Identity {
    auth: u64,
    integrity: u32,
    sid: String,
    restricted: bool,
}
fn token_data(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<usize>> {
    let mut n = 0;
    unsafe { GetTokenInformation(token, class, ptr::null_mut(), 0, &mut n) };
    if n == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut data = vec![0usize; (n as usize).div_ceil(size_of::<usize>())];
    check(unsafe { GetTokenInformation(token, class, data.as_mut_ptr().cast(), n, &mut n) })?;
    Ok(data)
}
fn identity(token: HANDLE) -> io::Result<Identity> {
    let stats = token_data(token, TokenStatistics)?;
    let user = token_data(token, TokenUser)?;
    let level = token_data(token, TokenIntegrityLevel)?;
    let container = token_data(token, TokenIsAppContainer)?;
    unsafe {
        let auth = (*(stats.as_ptr().cast::<TOKEN_STATISTICS>())).AuthenticationId;
        let sid = (*(user.as_ptr().cast::<TOKEN_USER>())).User.Sid;
        let label = (*(level.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()))
            .Label
            .Sid;
        let last = *GetSidSubAuthorityCount(label) as u32 - 1;
        let mut s = ptr::null_mut();
        check(ConvertSidToStringSidW(sid, &mut s))?;
        let mut n = 0;
        while *s.add(n) != 0 {
            n += 1
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s.cast());
        Ok(Identity {
            auth: ((auth.HighPart as u64) << 32) | auth.LowPart as u64,
            integrity: *GetSidSubAuthority(label, last),
            sid,
            restricted: IsTokenRestricted(token) != 0 || container[0] != 0,
        })
    }
}
fn process_identity(process: HANDLE) -> io::Result<Identity> {
    let mut token = ptr::null_mut();
    check(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
    let token = unsafe { File::from_raw_handle(token) };
    identity(token.as_raw_handle())
}
impl Identity {
    fn current() -> io::Result<Self> {
        let me = process_identity(unsafe { GetCurrentProcess() })?;
        if me.restricted {
            return Err(denied());
        }
        Ok(me)
    }
    fn name(&self) -> String {
        format!(
            r"\\.\pipe\FastFs.v1.{}.{:x}.{:x}",
            self.sid, self.auth, self.integrity
        )
    }
    fn matches(&self, peer: &Self) -> bool {
        !peer.restricted
            && self.sid == peer.sid
            && self.auth == peer.auth
            && self.integrity == peer.integrity
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn create(me: &Identity) -> io::Result<File> {
    let mut sd = ptr::null_mut();
    let acl = wide(&format!("D:P(A;;GA;;;{})", me.sid));
    unsafe {
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            1,
            &mut sd,
            ptr::null_mut(),
        ))?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as _,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let h = CreateNamedPipeW(
            wide(&me.name()).as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65536,
            65536,
            5000,
            &sa,
        );
        let error = io::Error::last_os_error();
        LocalFree(sd);
        if h == INVALID_HANDLE_VALUE {
            Err(error)
        } else {
            Ok(File::from_raw_handle(h))
        }
    }
}
fn frame(w: &mut File, bytes: &[u8]) -> io::Result<()> {
    w.write_all(&(u32::try_from(bytes.len()).map_err(io::Error::other)?).to_le_bytes())?;
    w.write_all(bytes)
}
fn receive(r: &mut File, limit: usize) -> io::Result<Vec<u8>> {
    let mut len = [0; 4];
    r.read_exact(&mut len)?;
    let n = u32::from_le_bytes(len) as usize;
    if n > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; n];
    r.read_exact(&mut bytes)?;
    Ok(bytes)
}
extern "system" fn event(ptr: *const u8, n: usize, ctx: *mut c_void) -> i32 {
    let (pipe, data) = unsafe { (&mut *ctx.cast::<File>(), std::slice::from_raw_parts(ptr, n)) };
    i32::from(frame(pipe, data).is_err())
}
fn request(pipe: &mut File, me: &Identity, base: &Path) -> io::Result<()> {
    let data = receive(pipe, LIMIT)?;
    // Validate the effective client token for this message, not a PID supplied by a caller.
    let h = pipe.as_raw_handle();
    check(unsafe { ImpersonateNamedPipeClient(h) })?;
    let mut token = ptr::null_mut();
    let opened = check(unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) });
    if unsafe { RevertToSelf() } == 0 {
        std::process::abort()
    }
    opened?;
    let token = unsafe { File::from_raw_handle(token) };
    if !me.matches(&identity(token.as_raw_handle())?) {
        return Err(denied());
    }
    let (cwd, cmd, args): (String, String, Vec<String>) = serde_json::from_slice(&data)?;
    if !Path::new(&cwd).is_absolute()
        || !matches!(cmd.as_str(), "ls" | "find" | "sed" | "cat" | "rg")
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    std::env::set_current_dir(cwd)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let probe = pipe.try_clone()?;
    let done = std::sync::Mutex::new(false);
    let wake = std::sync::Condvar::new();
    let status = std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut finished = done.lock().unwrap();
            while !*finished {
                finished = wake
                    .wait_timeout(finished, Duration::from_millis(100))
                    .unwrap()
                    .0;
                if !*finished
                    && unsafe {
                        PeekNamedPipe(
                            probe.as_raw_handle(),
                            ptr::null_mut(),
                            0,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        )
                    } == 0
                {
                    cancel.store(true, Ordering::Relaxed);
                    break;
                }
            }
        });
        let mut em = Emitter::new(event, (pipe as *mut File).cast(), Some(cancel.clone()));
        dispatch(&cmd, &args, &mut em);
        em.finish();
        *done.lock().unwrap() = true;
        wake.notify_one();
        if em.is_stopped() {
            130
        } else if em.error_count != 0 {
            2
        } else {
            u8::from(cmd == "rg" && !em.search_matched)
        }
    });
    std::env::set_current_dir(base)?;
    frame(pipe, &[0, status])?;
    // Client acknowledges only after it reads the final frame. Disconnecting
    // before this point would discard unread output from the pipe.
    pipe.read_exact(&mut [0])
}
pub fn serve() -> io::Result<()> {
    let me = Identity::current()?;
    let base = std::env::current_dir()?;
    let mut pipe = create(&me)?;
    loop {
        let h = pipe.as_raw_handle();
        if unsafe { ConnectNamedPipe(h, ptr::null_mut()) } == 0 {
            match unsafe { GetLastError() } {
                ERROR_PIPE_CONNECTED => (),
                ERROR_NO_DATA => {
                    unsafe {
                        DisconnectNamedPipe(h);
                    }
                    continue;
                }
                _ => return Err(io::Error::last_os_error()),
            }
        }
        let _ = request(&mut pipe, &me, &base);
        unsafe {
            DisconnectNamedPipe(h);
        }
    }
}
pub fn client(argv: &[String]) -> io::Result<u8> {
    if argv == ["--endpoint"] {
        println!("{}", Identity::current()?.name());
        return Ok(0);
    }
    let Some((cmd, args)) = argv.split_first() else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    if !matches!(cmd.as_str(), "rg" | "sed" | "cat" | "ls" | "find") {
        return Err(io::Error::other("resident mode supports file reads only"));
    }
    let me = Identity::current()?;
    let name = me.name();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut pipe = loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION | SECURITY_SQOS_PRESENT)
            .open(&name)
        {
            Ok(p) => break p,
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && std::time::Instant::now() < deadline =>
            unsafe {
                WaitNamedPipeW(wide(&name).as_ptr(), 250);
            },
            Err(e) => return Err(e),
        }
    };
    let mut pid = 0;
    check(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) })?;
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return Err(io::Error::last_os_error());
    }
    let peer = unsafe { File::from_raw_handle(h) };
    if !me.matches(&process_identity(peer.as_raw_handle())?) {
        return Err(denied());
    }
    let cwd = std::env::current_dir()?;
    let data = serde_json::to_vec(&(cwd, cmd, args))?;
    if data.len() > LIMIT {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    frame(&mut pipe, &data)?;
    let mut out = Output::console();
    loop {
        let bytes = receive(&mut pipe, u32::MAX as usize)?;
        if let [0, status] = bytes[..] {
            pipe.write_all(&[1])?;
            out.flush()?;
            return Ok(status);
        }
        out.event(&bytes)?;
    }
}
