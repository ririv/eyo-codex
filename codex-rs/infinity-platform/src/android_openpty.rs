//! Android Bionic 不导出 `openpty`，以 POSIX PTY 原语实现同一 ABI。

use libc::c_char;
use libc::c_int;
use libc::termios;
use libc::winsize;

/// 为本机执行器及 portable-pty 提供 Android openpty ABI。
///
/// # Safety
///
/// 调用方必须提供可写的 master/slave 指针；可选 name、termios 和 window-size
/// 指针必须满足 C openpty 接口约定。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn openpty(
    master_out: *mut c_int,
    slave_out: *mut c_int,
    name: *mut c_char,
    termios: *const termios,
    window_size: *const winsize,
) -> c_int {
    if master_out.is_null() || slave_out.is_null() {
        unsafe { *libc::__errno() = libc::EINVAL };
        return -1;
    }

    let master = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if master < 0 {
        return -1;
    }
    if unsafe { libc::grantpt(master) } != 0 || unsafe { libc::unlockpt(master) } != 0 {
        return unsafe { close_with_preserved_errno(master, -1) };
    }

    let mut slave_name = [0 as c_char; 128];
    let name_result = unsafe { libc::ptsname_r(master, slave_name.as_mut_ptr(), slave_name.len()) };
    if name_result != 0 {
        unsafe { *libc::__errno() = name_result };
        return unsafe { close_with_preserved_errno(master, -1) };
    }
    let slave = unsafe {
        libc::open(
            slave_name.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if slave < 0 {
        return unsafe { close_with_preserved_errno(master, -1) };
    }

    if !termios.is_null() && unsafe { libc::tcsetattr(slave, libc::TCSAFLUSH, termios) } != 0 {
        return unsafe { close_pair_with_preserved_errno(master, slave) };
    }
    if !window_size.is_null() && unsafe { libc::ioctl(slave, libc::TIOCSWINSZ, window_size) } != 0 {
        return unsafe { close_pair_with_preserved_errno(master, slave) };
    }
    if !name.is_null() {
        unsafe { libc::strcpy(name, slave_name.as_ptr()) };
    }
    unsafe {
        *master_out = master;
        *slave_out = slave;
    }
    0
}

unsafe fn close_with_preserved_errno(descriptor: c_int, result: c_int) -> c_int {
    let errno = unsafe { *libc::__errno() };
    unsafe { libc::close(descriptor) };
    unsafe { *libc::__errno() = errno };
    result
}

unsafe fn close_pair_with_preserved_errno(master: c_int, slave: c_int) -> c_int {
    let errno = unsafe { *libc::__errno() };
    unsafe {
        libc::close(slave);
        libc::close(master);
        *libc::__errno() = errno;
    }
    -1
}
