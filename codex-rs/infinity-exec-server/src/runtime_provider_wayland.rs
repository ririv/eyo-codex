//! Infinity Runtime Provider 的逐进程 Wayland fd 适配。

use std::io;
use std::io::IoSliceMut;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use codex_exec_server::ExecMetadata;
use infinity_exec_hooks::server::ProcessSpawnPreparation;
use infinity_exec_hooks::server::ProcessSpawnProvider;
use rustix::net::RecvAncillaryBuffer;
use rustix::net::RecvAncillaryMessage;
use rustix::net::RecvFlags;
use rustix::net::ReturnFlags;

pub const WAYLAND_CONTROL_SOCKET_ENV: &str = "INFINITY_WAYLAND_CONTROL_SOCKET";

#[derive(Debug)]
pub struct RuntimeProviderWaylandSpawnProvider {
    control_socket: PathBuf,
}

impl RuntimeProviderWaylandSpawnProvider {
    pub fn new(control_socket: PathBuf) -> Self {
        Self { control_socket }
    }

    fn request_wayland_socket(&self, thread_id: &str) -> io::Result<Option<std::os::fd::OwnedFd>> {
        let mut socket = UnixStream::connect(&self.control_socket)?;
        socket.write_all(thread_id.as_bytes())?;
        socket.write_all(b"\n")?;

        let mut status = [0_u8];
        let mut buffers = [IoSliceMut::new(&mut status)];
        let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        #[cfg(target_os = "linux")]
        let flags = RecvFlags::CMSG_CLOEXEC;
        #[cfg(not(target_os = "linux"))]
        let flags = RecvFlags::empty();
        let message = rustix::net::recvmsg(&socket, &mut buffers, &mut control, flags)?;
        if message.bytes != 1 || message.flags.contains(ReturnFlags::CTRUNC) {
            return Err(io::Error::other("invalid Wayland control response"));
        }
        match status[0] {
            0 => Ok(None),
            1 => {
                let descriptor = control
                    .drain()
                    .find_map(|message| match message {
                        RecvAncillaryMessage::ScmRights(mut descriptors) => descriptors.next(),
                        _ => None,
                    })
                    .ok_or_else(|| io::Error::other("Wayland response omitted its descriptor"))?;
                rustix::io::fcntl_setfd(&descriptor, rustix::io::FdFlags::empty())?;
                Ok(Some(descriptor))
            }
            status => Err(io::Error::other(format!(
                "invalid Wayland control status: {status}"
            ))),
        }
    }
}

impl ProcessSpawnProvider for RuntimeProviderWaylandSpawnProvider {
    fn prepare(&self, metadata: Option<&ExecMetadata>) -> Result<ProcessSpawnPreparation, String> {
        let Some(thread_id) = metadata
            .and_then(|metadata| metadata.thread_id.as_ref())
            .map(ToString::to_string)
        else {
            return Ok(ProcessSpawnPreparation::default());
        };
        let Some(descriptor) = self
            .request_wayland_socket(&thread_id)
            .map_err(|error| format!("failed to request Wayland socket: {error}"))?
        else {
            return Ok(ProcessSpawnPreparation::default());
        };
        let raw_descriptor = std::os::fd::AsRawFd::as_raw_fd(&descriptor);
        Ok(ProcessSpawnPreparation {
            environment: [("WAYLAND_SOCKET".to_string(), raw_descriptor.to_string())]
                .into_iter()
                .collect(),
            inherited_files: vec![descriptor],
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufRead;
    use std::io::BufReader;
    use std::io::IoSlice;
    use std::mem::MaybeUninit;
    use std::os::fd::AsFd;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixListener;
    use std::thread;

    use codex_protocol::ThreadId;
    use rustix::net::SendAncillaryBuffer;
    use rustix::net::SendAncillaryMessage;
    use rustix::net::SendFlags;
    use rustix::net::SocketFlags;
    use rustix::net::SocketType;

    use super::*;

    #[test]
    fn requests_a_fresh_descriptor_for_the_attributed_thread() {
        let directory = tempfile::tempdir().expect("tempdir");
        let socket_path = directory.path().join("wayland-control.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind control socket");
        let thread_id =
            ThreadId::from_string("019fdaf6-9fae-7580-9968-a0b7786578bd").expect("thread id");
        let expected_thread_id = thread_id.to_string();
        let (wayland_client, wayland_server) = rustix::net::socketpair(
            rustix::net::AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::empty(),
            None,
        )
        .expect("Wayland socket pair");

        let server = thread::spawn(move || {
            let (socket, _) = listener.accept().expect("accept control connection");
            let mut request = String::new();
            BufReader::new(&socket)
                .read_line(&mut request)
                .expect("read thread id");
            assert_eq!(request.trim_end(), expected_thread_id);

            let descriptors = [wayland_client.as_fd()];
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut control = SendAncillaryBuffer::new(&mut space);
            assert!(control.push(SendAncillaryMessage::ScmRights(&descriptors)));
            #[cfg(target_os = "linux")]
            let flags = SendFlags::NOSIGNAL;
            #[cfg(not(target_os = "linux"))]
            let flags = SendFlags::empty();
            let sent = rustix::net::sendmsg(&socket, &[IoSlice::new(&[1])], &mut control, flags)
                .expect("send Wayland descriptor");
            assert_eq!(sent, 1);
        });

        let provider = RuntimeProviderWaylandSpawnProvider::new(socket_path);
        let preparation = provider
            .prepare(Some(&ExecMetadata {
                thread_id: Some(thread_id),
                tool_call_id: None,
            }))
            .expect("prepare process");
        server.join().expect("control server");

        assert_eq!(preparation.inherited_files.len(), 1);
        let descriptor = &preparation.inherited_files[0];
        assert_eq!(
            preparation.environment.get("WAYLAND_SOCKET"),
            Some(&descriptor.as_raw_fd().to_string())
        );
        assert!(
            !rustix::io::fcntl_getfd(descriptor)
                .expect("descriptor flags")
                .contains(rustix::io::FdFlags::CLOEXEC)
        );
        rustix::io::write(&wayland_server, b"w").expect("write Wayland byte");
        let mut byte = [0_u8];
        assert_eq!(
            rustix::io::read(descriptor, &mut byte).expect("read Wayland byte"),
            1
        );
        assert_eq!(byte, [b'w']);
    }

    #[test]
    fn skips_wayland_without_thread_attribution() {
        let provider = RuntimeProviderWaylandSpawnProvider::new(PathBuf::from("unused"));
        let preparation = provider.prepare(None).expect("prepare process");
        assert!(preparation.environment.is_empty());
        assert!(preparation.inherited_files.is_empty());
    }
}
