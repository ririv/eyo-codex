//! 为 Infinity 在 Android 与桌面平台提供一致的文件锁调用。

use std::fs::File;
use std::fs::TryLockError;
use std::io;

/// 阻塞等待并获取文件独占锁。
///
/// 调用方必须让 `file` 的生命周期覆盖整个临界区；文件关闭时锁会自动释放。
pub fn lock(file: &File) -> io::Result<()> {
    imp::lock(file)
}

/// Acquires a blocking shared lock on the file.
pub fn lock_shared(file: &File) -> io::Result<()> {
    imp::lock_shared(file)
}

/// Releases the file's current lock without closing its descriptor.
pub fn unlock(file: &File) -> io::Result<()> {
    imp::unlock(file)
}

/// 尝试获取文件独占锁，并保留标准库的冲突错误语义。
///
/// 调用方必须让 `file` 的生命周期覆盖整个临界区；文件关闭时锁会自动释放。
pub fn try_lock(file: &File) -> Result<(), TryLockError> {
    imp::try_lock(file)
}

/// 尝试获取文件共享锁，并保留标准库的冲突错误语义。
///
/// 调用方必须让 `file` 的生命周期覆盖整个临界区；文件关闭时锁会自动释放。
pub fn try_lock_shared(file: &File) -> Result<(), TryLockError> {
    imp::try_lock_shared(file)
}

#[cfg(target_os = "android")]
mod imp {
    use std::fs::File;
    use std::fs::TryLockError;
    use std::io;
    use std::os::fd::AsRawFd;

    pub(super) fn lock(file: &File) -> io::Result<()> {
        flock(file, libc::LOCK_EX)
    }

    pub(super) fn lock_shared(file: &File) -> io::Result<()> {
        flock(file, libc::LOCK_SH)
    }

    pub(super) fn unlock(file: &File) -> io::Result<()> {
        flock(file, libc::LOCK_UN)
    }

    pub(super) fn try_lock(file: &File) -> Result<(), TryLockError> {
        match flock(file, libc::LOCK_EX | libc::LOCK_NB) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => Err(TryLockError::WouldBlock),
            Err(err) => Err(TryLockError::Error(err)),
        }
    }

    pub(super) fn try_lock_shared(file: &File) -> Result<(), TryLockError> {
        match flock(file, libc::LOCK_SH | libc::LOCK_NB) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => Err(TryLockError::WouldBlock),
            Err(err) => Err(TryLockError::Error(err)),
        }
    }

    fn flock(file: &File, operation: libc::c_int) -> io::Result<()> {
        loop {
            let result = unsafe { libc::flock(file.as_raw_fd(), operation) };
            if result == 0 {
                return Ok(());
            }

            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
    }
}

#[cfg(not(target_os = "android"))]
mod imp {
    use std::fs::File;
    use std::fs::TryLockError;
    use std::io;

    pub(super) fn lock(file: &File) -> io::Result<()> {
        file.lock()
    }

    pub(super) fn lock_shared(file: &File) -> io::Result<()> {
        file.lock_shared()
    }

    pub(super) fn unlock(file: &File) -> io::Result<()> {
        file.unlock()
    }

    pub(super) fn try_lock(file: &File) -> Result<(), TryLockError> {
        file.try_lock()
    }

    pub(super) fn try_lock_shared(file: &File) -> Result<(), TryLockError> {
        file.try_lock_shared()
    }
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::fs::TryLockError;

    use tempfile::TempDir;

    use super::lock;
    use super::lock_shared;
    use super::try_lock;
    use super::try_lock_shared;
    use super::unlock;

    #[test]
    fn exclusive_lock_blocks_another_writer_until_file_is_closed() {
        let directory = TempDir::new().expect("create temp dir");
        let path = directory.path().join("lock");
        let first = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .expect("open first handle");
        let second = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("open second handle");

        lock(&first).expect("acquire first lock");
        assert!(matches!(try_lock(&second), Err(TryLockError::WouldBlock)));

        drop(first);
        try_lock(&second).expect("reacquire after close");
    }

    #[test]
    fn shared_lock_blocks_writer_and_allows_another_reader() {
        let directory = TempDir::new().expect("create temp dir");
        let path = directory.path().join("shared-lock");
        let first = open_lock_file(&path, true);
        let second = open_lock_file(&path, false);
        let writer = open_lock_file(&path, false);

        try_lock_shared(&first).expect("acquire first shared lock");
        try_lock_shared(&second).expect("acquire second shared lock");
        assert!(matches!(try_lock(&writer), Err(TryLockError::WouldBlock)));

        drop((first, second));
        try_lock(&writer).expect("acquire writer after dropping readers");
    }

    #[test]
    fn unlock_releases_shared_lock_without_closing_file() {
        let directory = TempDir::new().expect("create temp dir");
        let path = directory.path().join("lock");
        let reader = open_lock_file(&path, true);
        let writer = open_lock_file(&path, false);

        lock_shared(&reader).expect("acquire shared lock");
        assert!(matches!(try_lock(&writer), Err(TryLockError::WouldBlock)));
        unlock(&reader).expect("release shared lock");
        try_lock(&writer).expect("acquire exclusive lock while reader remains open");
    }

    fn open_lock_file(path: &std::path::Path, create: bool) -> std::fs::File {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(create)
            .truncate(false)
            .open(path)
            .expect("open lock file")
    }
}
