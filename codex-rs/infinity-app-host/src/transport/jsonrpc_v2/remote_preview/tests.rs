use super::*;
use russh_sftp::protocol::{
    Data, FileAttributes, Handle, OpenFlags, Status, StatusCode as SftpStatus,
};
use russh_sftp::server::Handler;

const END: u64 = 10_000_000;

#[test]
fn resolves_closed_open_ended_and_suffix_ranges() {
    assert_eq!(range("bytes=50-90", 100), Some(50..=90));
    assert_eq!(range("bytes=90-120", 100), Some(90..=99));
    assert_eq!(range("bytes=91-", 100), Some(91..=99));
    assert_eq!(range("bytes=-12", 100), Some(88..=99));
    assert_eq!(range("bytes=100-", 100), None);
    assert_eq!(range("bytes=0-0", 0), None);
    assert_eq!(range("bytes=0-3,7-8", 100), None);
}

/// 测试数据面和 SFTP 读块之间的真实偏移，不启动外部 SSH 服务。
#[tokio::test]
async fn sftp_preview_requests_the_range_from_the_remote_handle() -> anyhow::Result<()> {
    let reads = Arc::new(Mutex::new(Vec::new()));
    let (client_io, server_io) = tokio::io::duplex(128 * 1024);
    russh_sftp::server::run(server_io, TestSftp(Arc::clone(&reads))).await;
    let session = Arc::new(SftpSession::new(client_io).await?);
    let previews = RemotePreviews::default();
    let id = Uuid::new_v4();
    previews.leases.lock().unwrap().insert(
        id,
        Lease {
            owner: 7,
            reader: Reader::Sftp {
                session,
                path: "/report.pdf".to_owned(),
            },
            mime: "application/pdf".to_owned(),
            size: END,
            touched: Instant::now(),
            closed: CancellationToken::new(),
        },
    );
    let port = previews.listen().await?;
    let url = format!("http://127.0.0.1:{port}/preview/{id}/report.pdf");
    let client = reqwest::Client::new();
    let reply = client
        .get(&url)
        .header(header::RANGE, "bytes=-8")
        .send()
        .await?;
    assert_eq!(reply.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        reply.headers()[header::CONTENT_RANGE],
        "bytes 9999992-9999999/10000000"
    );
    assert_eq!(reply.bytes().await?.as_ref(), &[42; 8]);
    {
        let reads = reads.lock().unwrap();
        assert_eq!(reads.first().unwrap().0, END - 8);
        assert!(reads.iter().all(|(offset, _)| *offset >= END - 8));
    }
    previews.close_connection(7);
    assert_eq!(
        client.get(url).send().await?.status(),
        StatusCode::NOT_FOUND
    );
    Ok(())
}

struct TestSftp(Arc<Mutex<Vec<(u64, u32)>>>);

impl Handler for TestSftp {
    type Error = SftpStatus;

    fn unimplemented(&self) -> Self::Error {
        SftpStatus::OpUnsupported
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        assert_eq!(filename, "/report.pdf");
        assert_eq!(flags.bits(), OpenFlags::READ.bits());
        Ok(Handle {
            id,
            handle: "report".to_owned(),
        })
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        assert_eq!(handle, "report");
        self.0.lock().unwrap().push((offset, len));
        if offset >= END {
            return Err(SftpStatus::Eof);
        }
        Ok(Data {
            id,
            data: vec![42; (END - offset).min(len.into()) as usize],
        })
    }

    async fn close(&mut self, id: u32, _: String) -> Result<Status, Self::Error> {
        Ok(Status {
            id,
            status_code: SftpStatus::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }
}
