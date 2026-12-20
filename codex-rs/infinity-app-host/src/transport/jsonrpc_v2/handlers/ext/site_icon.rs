use std::net::IpAddr;
use std::net::Ipv4Addr;
use std::time::Duration;

use base64::Engine;
use html5gum::DefaultEmitter;
use html5gum::Token;
use html5gum::Tokenizer;
use reqwest::Client;
use reqwest::Response;
use reqwest::header::CONTENT_TYPE;
use reqwest::redirect::Policy;
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::Semaphore;
use url::Url;

const MAX_ICON_BYTES: usize = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);
// 小图标的响应头和正文可能分开到达，不能和首页发现共用短请求时限。
const ICON_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15);
static REQUEST_SLOTS: Semaphore = Semaphore::const_new(4);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Params {
    origin: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum SiteIcon {
    Available { data_url: String },
    Unavailable,
}

pub(super) async fn load(params: Params) -> SiteIcon {
    match fetch(params).await {
        Some(data_url) => SiteIcon::Available { data_url },
        None => SiteIcon::Unavailable,
    }
}

fn site_url(origin: &str) -> Option<Url> {
    let url = Url::parse(origin).ok()?;
    let host = url.domain()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || url.origin().ascii_serialization() != origin
        || !host.contains('.')
        || host.ends_with('.')
        || host.ends_with(".home.arpa")
        || host == "home.arpa"
        || [".local", ".internal", ".localhost", ".test", ".invalid"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
    {
        return None;
    }
    Some(url)
}

struct IconDeclaration {
    url: Option<Url>,
    head_complete: bool,
}

fn icon_declaration(site: &Url, html: &[u8]) -> IconDeclaration {
    let mut emitter = DefaultEmitter::default();
    emitter.naively_switch_states(true);
    let mut base = None;
    let mut hrefs = Vec::new();
    let mut template_depth = 0usize;
    let mut head_complete = false;
    for token in Tokenizer::new_with_emitter(html, emitter).flatten() {
        match token {
            Token::StartTag(tag) if tag.name == b"template" => template_depth += 1,
            Token::EndTag(tag) if tag.name == b"template" => {
                template_depth = template_depth.saturating_sub(1);
            }
            Token::EndTag(tag) if template_depth == 0 && tag.name == b"head" => {
                head_complete = true;
                break;
            }
            Token::StartTag(tag) if template_depth == 0 => {
                if tag.name == b"body" {
                    head_complete = true;
                    break;
                }
                let attr = |name: &[u8]| std::str::from_utf8(&tag.attributes.get(name)?.value).ok();
                if tag.name == b"base" && base.is_none() {
                    base = attr(b"href").and_then(|href| site.join(href).ok());
                }
                if tag.name == b"link"
                    && attr(b"rel").is_some_and(|rel| {
                        rel.split_ascii_whitespace()
                            .any(|word| word.eq_ignore_ascii_case("icon"))
                    })
                    && let Some(href) = attr(b"href").filter(|href| !href.trim().is_empty())
                {
                    hrefs.push(href.to_owned());
                }
            }
            _ => {}
        }
    }
    // 同一站点沿用已经核验和固定的 DNS；不能让网页声明把宿主请求转到另一台机器。
    let base = base.as_ref().unwrap_or(site);
    let url = hrefs.into_iter().find_map(|href| {
        let mut url = base.join(&href).ok()?;
        if url.origin() != site.origin() || !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        url.set_fragment(None);
        Some(url)
    });
    IconDeclaration { url, head_complete }
}

fn may_finish_html_head(bytes: &[u8]) -> bool {
    bytes
        .windows(6)
        .any(|window| window.eq_ignore_ascii_case(b"</head"))
        || bytes
            .windows(5)
            .any(|window| window.eq_ignore_ascii_case(b"<body"))
}

fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !ip.is_private()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && ip != Ipv4Addr::BROADCAST
                && !matches!(
                    (a, b, c),
                    (0 | 127 | 224..=255, ..)
                        | (100, 64..=127, _)
                        | (192, 0, 0)
                        | (192, 88, 99)
                        | (198, 18 | 19, _)
                )
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            // 只接受公网单播，排除文档地址及可能转译到其他地址的特殊网段。
            matches!(a, 0x2000..=0x3fff)
                && !matches!((a, b), (0x2001, 0..=0x01ff | 0x0db8) | (0x2002 | 0x3fff, _))
        }
    }
}

async fn fetch(params: Params) -> Option<String> {
    let site = site_url(&params.origin)?;
    let host = site.domain()?;
    let _slot = tokio::time::timeout(TIMEOUT, REQUEST_SLOTS.acquire())
        .await
        .ok()?
        .ok()?;
    let addresses: Vec<_> = tokio::time::timeout(TIMEOUT, tokio::net::lookup_host((host, 443)))
        .await
        .ok()?
        .ok()?
        .collect();
    if addresses.is_empty() || !addresses.iter().all(|addr| public_address(addr.ip())) {
        return None;
    }
    // 固定已核验的地址，避免实际连接时重新解析；TLS 仍验证原站点域名。
    let client = || {
        Client::builder()
            .use_rustls_tls()
            .timeout(TIMEOUT)
            .redirect(Policy::none())
            .no_proxy()
            .resolve_to_addrs(host, &addresses)
            .build()
            .ok()
    };
    let url = match read_site_icon_declaration(&client()?, &site).await {
        Some(url) => url,
        // HTML 没有可用声明时，按浏览器惯例查找站点根目录的图标。
        None => site.join("/favicon.ico").ok()?,
    };
    // 首页读到 head 就停止，不等待整页下载。图标用独立连接，避免网站未处理
    // 被中断的 HTTP/2 流时连带卡住同连接的图标请求。
    let response = client()?
        .get(url)
        .timeout(ICON_DOWNLOAD_TIMEOUT)
        .send()
        .await
        .ok()?;
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|len| len > MAX_ICON_BYTES as u64)
    {
        return None;
    }
    let mime = image_mime(response.headers().get(CONTENT_TYPE)?.to_str().ok()?)?;
    let (bytes, complete) = read_prefix(response, MAX_ICON_BYTES).await?;
    if !complete {
        return None;
    }
    if !matches_image(mime, &bytes) {
        return None;
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(format!("data:{mime};base64,{encoded}"))
}

async fn read_site_icon_declaration(client: &Client, site: &Url) -> Option<Url> {
    let mut response = client.get(site.clone()).send().await.ok()?;
    if !response.status().is_success()
        || !mime_without_parameters(response.headers().get(CONTENT_TYPE)?.to_str().ok()?)?
            .eq_ignore_ascii_case("text/html")
    {
        return None;
    }
    let mut head = Vec::new();
    let mut potential_end = false;
    while let Some(chunk) = response.chunk().await.ok()? {
        let before = head.len();
        let remaining = MAX_ICON_BYTES - before;
        head.extend_from_slice(&chunk[..remaining.min(chunk.len())]);
        if head.len() == MAX_ICON_BYTES {
            break;
        }
        // 只在新增内容可能闭合 head 时解析；分块可能切断标签。页正文无需读完。
        potential_end |= may_finish_html_head(&head[before.saturating_sub(5)..]);
        if potential_end && chunk.contains(&b'>') {
            let declaration = icon_declaration(site, &head);
            if declaration.head_complete {
                return declaration.url;
            }
            potential_end = false;
        }
    }
    icon_declaration(site, &head).url
}

async fn read_prefix(mut response: Response, limit: usize) -> Option<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        let remaining = limit - bytes.len();
        bytes.extend_from_slice(&chunk[..remaining.min(chunk.len())]);
        if chunk.len() > remaining {
            return Some((bytes, false));
        }
    }
    Some((bytes, true))
}

fn mime_without_parameters(content_type: &str) -> Option<&str> {
    content_type.split(';').next().map(str::trim)
}

fn image_mime(content_type: &str) -> Option<&'static str> {
    match mime_without_parameters(content_type)?
        .to_ascii_lowercase()
        .as_str()
    {
        "image/x-icon" | "image/vnd.microsoft.icon" => Some("image/x-icon"),
        "image/png" => Some("image/png"),
        "image/jpeg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        "image/svg+xml" => Some("image/svg+xml"),
        _ => None,
    }
}

fn matches_image(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "image/x-icon" => bytes.starts_with(&[0, 0, 1, 0]),
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        "image/svg+xml" => std::str::from_utf8(bytes).is_ok_and(is_svg),
        _ => false,
    }
}

fn is_svg(text: &str) -> bool {
    // 前端只在 <img> 图像模式下消费 SVG，不把站点 XML 插到应用文档中。
    let mut root = false;
    for token in xmlparser::Tokenizer::from(text) {
        match token {
            Ok(xmlparser::Token::ElementStart { local, .. }) if !root => {
                if local.as_str() != "svg" {
                    return false;
                }
                root = true;
            }
            Err(_) => return false,
            _ => {}
        }
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accepts_canonical_https_origins() {
        assert_eq!(
            site_url("https://docs.python.org").unwrap().as_str(),
            "https://docs.python.org/"
        );
        for input in [
            "http://docs.python.org",
            "https://user@docs.python.org",
            "https://docs.python.org:8443",
            "https://docs.python.org/article",
            "https://docs.python.org?search=private",
            "https://docs.python.org/#private",
            "https://127.0.0.1",
            "https://[::1]",
            "https://phone.home.arpa",
        ] {
            assert!(site_url(input).is_none(), "{input}");
        }
    }

    #[test]
    fn only_accepts_public_addresses() {
        for ip in ["1.1.1.1", "2606:4700:4700::1111"] {
            assert!(public_address(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "127.0.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "192.0.2.1",
            "::ffff:127.0.0.1",
            "fe80::1",
            "fd00::1",
            "2001:db8::1",
        ] {
            assert!(!public_address(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn only_encodes_supported_image_bytes() {
        assert_eq!(image_mime("image/vnd.microsoft.icon"), Some("image/x-icon"));
        assert_eq!(image_mime("text/html"), None);
        assert_eq!(image_mime("image/svg+xml"), Some("image/svg+xml"));
        assert!(matches_image("image/x-icon", &[0, 0, 1, 0, 1, 0]));
        assert!(!matches_image("image/x-icon", b"<html>"));
        assert!(matches_image(
            "image/svg+xml",
            br#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg"><path d="M0 0"/></svg>"#,
        ));
        assert!(!matches_image("image/svg+xml", b"<html><svg /></html>"));
    }

    #[test]
    fn discovers_the_declared_svg_with_a_standard_html_tokenizer() {
        let site = site_url("https://vite.dev").unwrap();
        let html = br#"<head>
            <!-- <link rel="icon" href="/comment.svg"> -->
            <script>let ignored = '<link rel="icon" href="/script.svg">'</script>
            <template><link rel="icon" href="/template.svg"></template>
            <link rel="apple-touch-icon" href="/touch.png">
            <link rel="icon" href="//other.example/cross-origin.svg">
            <LINK HREF='/logo-without-border.svg?v=1&amp;a=2#fragment' TYPE=image/svg+xml REL="shortcut ICON">
            </head>"#;
        assert_eq!(
            icon_declaration(&site, html).url.unwrap().as_str(),
            "https://vite.dev/logo-without-border.svg?v=1&a=2",
        );
    }

    #[test]
    fn uses_the_document_base_for_relative_icon_paths() {
        let site = site_url("https://vite.dev").unwrap();
        let html = br#"<head><link rel=icon href=icon.png><base href=/assets/></head>"#;
        assert_eq!(
            icon_declaration(&site, html).url.unwrap().as_str(),
            "https://vite.dev/assets/icon.png",
        );
    }

    #[test]
    fn stops_at_the_actual_head_end_not_at_a_marker_in_script() {
        let site = site_url("https://vite.dev").unwrap();
        let script = b"<head><script>const ignored = '</head>';</script>";
        assert!(may_finish_html_head(script));
        assert!(!icon_declaration(&site, script).head_complete);
        let delivered = b"</HE";
        assert!(!may_finish_html_head(delivered));
        assert!(may_finish_html_head(
            &[delivered.as_slice(), b"AD>"].concat()
        ));
        assert!(icon_declaration(&site, b"<head><title>Vite</title></HEAD>").head_complete);
    }
}
