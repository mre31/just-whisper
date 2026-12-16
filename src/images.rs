//! Images the assistant shows on its card. The app downloads, validates and
//! decodes them, then hands the Shell raw RGBA pixels. Untrusted image data is
//! never decoded inside GNOME Shell, where a decoder crash would end the session.

use anyhow::{Context, Result, bail};
use gtk::{gdk_pixbuf, prelude::*};
use serde::Serialize;
use std::{
    cell::Cell,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::Write,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

pub const MAX_IMAGES: usize = 4;
const MAX_EDGE: i32 = 1000;
const MAX_PIXELS: i64 = 60_000_000;
const MAX_IMAGE_BYTES: u64 = 12 * 1024 * 1024;
const MAX_PAGE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
// A generic browser identity. Many sites hide preview tags from bots.
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageState {
    Loading,
    Ready,
    Failed,
}

/// One `![caption](url)` line of an answer, as the card shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CardImage {
    pub url: String,
    pub state: ImageState,
    /// Raw RGBA file in the image cache, `width * height * 4` bytes.
    pub path: Option<String>,
    pub width: i32,
    pub height: i32,
}

/// Whether a discarded fetch's cache file may still be needed. Fetches of one
/// image share a file, and a pending fetch may be about to show it, so a
/// stale result keeps its file while any image still loads or shows it.
/// `clear` removes whatever is left when the chat closes.
pub fn in_use<'a>(images: impl IntoIterator<Item = &'a CardImage>, path: &Path) -> bool {
    let path = path.to_string_lossy();
    images.into_iter().any(|image| {
        image.state == ImageState::Loading || image.path.as_deref() == Some(path.as_ref())
    })
}

impl CardImage {
    pub fn loading(url: String) -> Self {
        Self {
            url,
            state: ImageState::Loading,
            path: None,
            width: 0,
            height: 0,
        }
    }

    pub fn resolve(&mut self, result: Result<Pixels>) {
        match result {
            Ok(pixels) => {
                self.state = ImageState::Ready;
                self.path = Some(pixels.path.to_string_lossy().into_owned());
                self.width = pixels.width;
                self.height = pixels.height;
            }
            Err(error) => {
                trace!("image.failed {error:#}");
                self.state = ImageState::Failed;
            }
        }
    }
}

pub struct Pixels {
    pub path: PathBuf,
    pub width: i32,
    pub height: i32,
}

pub fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")
        })
        .join("just-whisper/images")
}

/// Removes every cached image. Called when a chat closes and at startup.
pub fn clear() {
    let _ = fs::remove_dir_all(cache_dir());
}

/// Image lines of an answer: a line holding only `![caption](url)`.
/// The card renders exactly these lines as images.
pub fn wanted(answer: &str) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    // The card's parseAnswer reads the same lines: fenced code only shows
    // image syntax, it never loads it.
    let mut fence: Option<(char, usize)> = None;
    for line in answer.lines() {
        if let Some((mark, len)) = fence {
            if fence_marker(line)
                .is_some_and(|(c, n, rest)| c == mark && n >= len && rest.is_empty())
            {
                fence = None;
            }
            continue;
        }
        if let Some(url) = image_line(line) {
            if !urls.iter().any(|u| u == url) {
                urls.push(url.to_owned());
            }
            if urls.len() == MAX_IMAGES {
                break;
            }
        } else if let Some((mark, len, _)) = fence_marker(line) {
            fence = Some((mark, len));
        }
    }
    urls
}

/// The URL of a `![caption](url)` line that the card shows as an image.
fn image_line(line: &str) -> Option<&str> {
    let (alt, target) = line.trim().strip_prefix("![")?.split_once("](")?;
    let url = target.strip_suffix(')')?;
    let valid = !alt.contains(']')
        && !url.is_empty()
        && !url.contains(char::is_whitespace)
        && (is_web(url) || is_local(url));
    valid.then_some(url)
}

/// A line opening or closing a code fence: its character, length and the
/// rest of the line after the marker.
fn fence_marker(line: &str) -> Option<(char, usize, &str)> {
    let line = line.trim_start();
    let mark = line.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = line.chars().take_while(|c| *c == mark).count();
    (len >= 3).then(|| (mark, len, line[len..].trim()))
}

fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

fn is_local(url: &str) -> bool {
    url.starts_with('/') || url.starts_with("~/") || url.starts_with("file:///")
}

/// Loads an image for the card. A web page stands for its preview image.
pub fn fetch(url: &str) -> Result<Pixels> {
    if is_local(url) {
        return local(url);
    }
    let response = get(url, MAX_IMAGE_BYTES)?;
    if response.content_type.starts_with("image/") {
        return decode(url, &response.body);
    }
    anyhow::ensure!(
        response.content_type.contains("html"),
        "Desteklenmeyen içerik: {}",
        response.content_type
    );
    let page =
        String::from_utf8_lossy(&response.body[..response.body.len().min(MAX_PAGE_BYTES as usize)]);
    let preview = preview_image(&page)
        .map(|found| join(&response.url, &found))
        .context("Sayfada önizleme görseli yok")?;
    let image = get(&preview, MAX_IMAGE_BYTES)?;
    anyhow::ensure!(
        image.content_type.starts_with("image/"),
        "Önizleme bir görsel değil"
    );
    decode(url, &image.body)
}

fn local(url: &str) -> Result<Pixels> {
    let path = if let Some(rest) = url.strip_prefix("file://") {
        PathBuf::from(percent_decode(rest))
    } else if let Some(rest) = url.strip_prefix("~/") {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest)
    } else {
        PathBuf::from(url)
    };
    let meta = fs::metadata(&path).context("Görsel dosyası bulunamadı")?;
    anyhow::ensure!(meta.is_file(), "Görsel bir dosya değil");
    anyhow::ensure!(meta.len() <= MAX_IMAGE_BYTES, "Görsel çok büyük");
    decode(url, &fs::read(&path).context("Görsel okunamadı")?)
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(value) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(value);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decodes with gdk-pixbuf, refusing huge or vector images before their
/// pixels are allocated, and stores a downscaled RGBA copy.
fn decode(key: &str, data: &[u8]) -> Result<Pixels> {
    let loader = gdk_pixbuf::PixbufLoader::new();
    let refused = Rc::new(Cell::new(false));
    let flag = refused.clone();
    loader.connect_size_prepared(move |loader, width, height| {
        let vector = loader
            .format()
            .and_then(|format| format.name())
            .is_some_and(|name| name.contains("svg"));
        if vector || width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > MAX_PIXELS
        {
            flag.set(true);
            loader.set_size(1, 1);
            return;
        }
        let fit = (f64::from(MAX_EDGE) / f64::from(width.max(height))).min(1.0);
        loader.set_size(
            ((f64::from(width) * fit).round() as i32).max(1),
            ((f64::from(height) * fit).round() as i32).max(1),
        );
    });
    for chunk in data.chunks(64 * 1024) {
        if refused.get() {
            break;
        }
        if let Err(error) = loader.write(chunk) {
            let _ = loader.close();
            bail!("Görsel çözülemedi: {error}");
        }
    }
    let _ = loader.close();
    anyhow::ensure!(!refused.get(), "Görsel çok büyük veya desteklenmiyor");
    let mut pixbuf = loader.pixbuf().context("Görsel çözülemedi")?;
    let (width, height) = (pixbuf.width(), pixbuf.height());
    if width.max(height) > MAX_EDGE {
        let fit = f64::from(MAX_EDGE) / f64::from(width.max(height));
        pixbuf = pixbuf
            .scale_simple(
                ((f64::from(width) * fit).round() as i32).max(1),
                ((f64::from(height) * fit).round() as i32).max(1),
                gdk_pixbuf::InterpType::Bilinear,
            )
            .context("Görsel küçültülemedi")?;
    }
    if !pixbuf.has_alpha() {
        pixbuf = pixbuf
            .add_alpha(false, 0, 0, 0)
            .context("Görsel dönüştürülemedi")?;
    }
    anyhow::ensure!(
        pixbuf.bits_per_sample() == 8 && pixbuf.n_channels() == 4,
        "Beklenmeyen görsel biçimi"
    );
    let (width, height) = (pixbuf.width(), pixbuf.height());
    let stride = pixbuf.rowstride() as usize;
    let row = width as usize * 4;
    let bytes = pixbuf.read_pixel_bytes();
    let mut packed = Vec::with_capacity(row * height as usize);
    for y in 0..height as usize {
        packed.extend_from_slice(&bytes[y * stride..y * stride + row]);
    }

    let dir = cache_dir();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .context("Görsel önbelleği oluşturulamadı")?;
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    let path = dir.join(format!("{:016x}-{width}x{height}.rgba", hasher.finish()));
    // Two turns can fetch the same image at once. Each writes its own file,
    // and the atomic rename leaves one complete copy in place.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let partial = path.with_extension(format!(
        "{}-{}.part",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&partial)
        .context("Görsel kaydedilemedi")?;
    let written = file.write_all(&packed);
    drop(file);
    if let Err(error) = written.and_then(|()| fs::rename(&partial, &path)) {
        let _ = fs::remove_file(&partial);
        return Err(error).context("Görsel kaydedilemedi");
    }
    Ok(Pixels {
        path,
        width,
        height,
    })
}

struct Response {
    body: Vec<u8>,
    content_type: String,
    url: String,
}

struct Target {
    host: String,
    port: u16,
}

fn target(url: &str) -> Result<Target> {
    let (scheme, rest) = url.split_once("://").context("Geçersiz adres")?;
    let port = match scheme {
        "https" => 443,
        "http" => 80,
        _ => bail!("Yalnızca web adresleri açılır"),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    anyhow::ensure!(!authority.contains('@'), "Geçersiz adres");
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, number)) => (host, number.parse().context("Geçersiz port")?),
        None => (authority, port),
    };
    anyhow::ensure!(
        !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.'),
        "Geçersiz sunucu adı"
    );
    Ok(Target {
        host: host.to_ascii_lowercase(),
        port,
    })
}

/// Only the public internet. The assistant must not reach this machine or
/// the local network through the image loader.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return public_v4(v4);
            }
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || (first == 0x2001 && v6.segments()[1] == 0x0db8)
                || v6 == Ipv6Addr::LOCALHOST)
        }
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || a == 0
        || a >= 240
        || (a == 100 && (64..128).contains(&b))
        || (a == 198 && (b == 18 || b == 19)))
}

fn get(url: &str, limit: u64) -> Result<Response> {
    let mut current = url.to_owned();
    for _ in 0..=MAX_REDIRECTS {
        let site = target(&current)?;
        // Resolve once, check, and pin curl to that address so DNS cannot
        // swap in a private one between the check and the request.
        let address = (site.host.as_str(), site.port)
            .to_socket_addrs()
            .context("Sunucu bulunamadı")?
            .find(|address| is_public(address.ip()))
            .context("Yerel ağ adreslerine bağlanılmaz")?;
        let pinned = match address.ip() {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        };
        let body = tempfile()?;
        let mut command = Command::new("curl");
        command
            // --disable must come first: a ~/.curlrc with `location` would
            // follow redirects past the per-hop address check.
            .arg("--disable")
            // A proxy would resolve the host itself and skip the pinned,
            // checked address. Images always connect directly.
            .args(["--noproxy", "*"])
            .args(["--silent", "--show-error", "--compressed"])
            .args([
                "--proto",
                "=http,https",
                "--max-time",
                "12",
                "--connect-timeout",
                "6",
            ])
            .args(["--max-filesize", &limit.to_string()])
            .args(["--user-agent", USER_AGENT])
            .args([
                "--header",
                "Accept: text/html,image/avif,image/webp,image/*;q=0.9,*/*;q=0.5",
            ])
            .args([
                "--resolve",
                &format!("{}:{}:{pinned}", site.host, site.port),
            ])
            .args([
                "--write-out",
                "%{http_code}\n%{content_type}\n%{redirect_url}",
            ])
            .arg("--output")
            .arg(&body)
            .arg("--")
            .arg(&current)
            .stdin(Stdio::null());
        crate::process::stop_with_parent(&mut command);
        let output = command
            .output()
            .context("Görsel indirmek için curl gerekli");
        let data = fs::read(&body);
        let _ = fs::remove_file(&body);
        let output = output?;
        if !output.status.success() {
            bail!(
                "İndirilemedi: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let info = String::from_utf8_lossy(&output.stdout);
        let mut fields = info.split('\n');
        let status: u16 = fields.next().unwrap_or("0").trim().parse().unwrap_or(0);
        let content_type = fields.next().unwrap_or("").trim().to_ascii_lowercase();
        let redirect = fields.next().unwrap_or("").trim().to_owned();
        if (300..400).contains(&status) && !redirect.is_empty() {
            current = redirect;
            continue;
        }
        anyhow::ensure!((200..300).contains(&status), "Sunucu {status} döndürdü");
        let body = data.context("İndirilen veri okunamadı")?;
        anyhow::ensure!(body.len() as u64 <= limit, "Dosya çok büyük");
        return Ok(Response {
            body,
            content_type,
            url: current,
        });
    }
    bail!("Çok fazla yönlendirme")
}

fn tempfile() -> Result<PathBuf> {
    let dir = cache_dir();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .context("Görsel önbelleği oluşturulamadı")?;
    let mut hasher = DefaultHasher::new();
    std::time::SystemTime::now().hash(&mut hasher);
    std::thread::current().id().hash(&mut hasher);
    Ok(dir.join(format!("{:016x}.download", hasher.finish())))
}

/// The page's preview image from Open Graph or Twitter card tags.
fn preview_image(html: &str) -> Option<String> {
    const KEYS: [&str; 5] = [
        "og:image:secure_url",
        "og:image:url",
        "og:image",
        "twitter:image",
        "twitter:image:src",
    ];
    let mut best: Option<(usize, String)> = None;
    for tag in html.split("<meta").skip(1) {
        let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
        let key = attribute(tag, "property").or_else(|| attribute(tag, "name"));
        let Some(rank) = key.and_then(|key| KEYS.iter().position(|k| key.eq_ignore_ascii_case(k)))
        else {
            continue;
        };
        let Some(content) = attribute(tag, "content").filter(|c| !c.is_empty()) else {
            continue;
        };
        if best.as_ref().is_none_or(|(current, _)| rank < *current) {
            best = Some((rank, unescape(&content)));
        }
    }
    best.map(|(_, url)| url)
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut search = 0;
    while let Some(found) = lower[search..].find(name) {
        let start = search + found;
        search = start + name.len();
        let before = lower[..start].chars().last();
        if before.is_some_and(|c| !c.is_whitespace()) {
            continue;
        }
        let rest = tag[search..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let quote = rest.chars().next()?;
        if quote == '"' || quote == '\'' {
            let value = &rest[1..];
            return Some(value[..value.find(quote)?].to_owned());
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .unwrap_or(rest.len());
        return Some(rest[..end].to_owned());
    }
    None
}

fn unescape(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&#38;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

/// Resolves a reference found on `base`.
fn join(base: &str, reference: &str) -> String {
    if is_web(reference) {
        return reference.to_owned();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
    if let Some(path) = reference.strip_prefix("//") {
        return format!("{scheme}://{path}");
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if reference.starts_with('/') {
        return format!("{scheme}://{authority}{reference}");
    }
    let path = rest[authority.len()..]
        .split(['?', '#'])
        .next()
        .unwrap_or_default();
    let dir = &path[..path.rfind('/').map_or(0, |index| index + 1)];
    let dir = if dir.is_empty() { "/" } else { dir };
    format!("{scheme}://{authority}{dir}{reference}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_whole_image_lines() {
        let answer = "Bir kedi:\n\n![Tekir](https://example.com/kedi.jpg)\n\
            Metin ![satır içi](https://x.y/z.png) burada\n![](~/Resimler/a.png)\n\
            ![tekrar](https://example.com/kedi.jpg)\n![kötü](javascript:alert(1))";
        assert_eq!(
            wanted(answer),
            vec!["https://example.com/kedi.jpg", "~/Resimler/a.png"]
        );
    }

    #[test]
    fn skips_image_syntax_inside_code_fences() {
        let examples: String = (0..5)
            .map(|i| format!("![örnek](https://example.com/{i}.png)\n"))
            .collect();
        let answer = format!(
            "Söz dizimi:\n````md\n{examples}```\nhâlâ kod\n````\n\
             ![gerçek](https://example.org/kedi.jpg)\n~~~\n![yok](https://example.org/x.png)"
        );
        assert_eq!(wanted(&answer), vec!["https://example.org/kedi.jpg"]);
    }

    #[test]
    fn refuses_local_network_addresses() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.5",
            "169.254.1.1",
            "100.64.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["93.184.216.34", "2606:4700::6810:84e5"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
        assert!(target("ftp://example.com/a").is_err());
        assert!(target("https://user@example.com/").is_err());
        assert_eq!(target("https://Example.com:8443/a").unwrap().port, 8443);
        assert!(get("http://localhost/", 1024).is_err());
    }

    #[test]
    fn reads_preview_tags_and_resolves_them() {
        let html = r#"<head><meta name="twitter:image" content="/t.png">
            <meta content="https://cdn.example.com/a.jpg?w=1&amp;h=2" property="og:image" /></head>"#;
        assert_eq!(
            preview_image(html).as_deref(),
            Some("https://cdn.example.com/a.jpg?w=1&h=2")
        );
        assert_eq!(
            join("https://site.org/a/b?q=1", "/img/x.png"),
            "https://site.org/img/x.png"
        );
        assert_eq!(
            join("https://site.org/a/b", "x.png"),
            "https://site.org/a/x.png"
        );
        assert_eq!(
            join("https://site.org", "//cdn.org/x.png"),
            "https://cdn.org/x.png"
        );
    }

    #[test]
    fn decodes_downscales_and_rejects_vectors() {
        let dir = std::env::temp_dir().join(format!("jw-images-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let png = dir.join("wide.png");
        let pixbuf =
            gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 2400, 600).unwrap();
        pixbuf.fill(0x3366ccff);
        pixbuf.savev(&png, "png", &[]).unwrap();
        let pixels = fetch(png.to_str().unwrap()).unwrap();
        assert_eq!((pixels.width, pixels.height), (1000, 250));
        assert_eq!(fs::read(&pixels.path).unwrap().len(), 1000 * 250 * 4);
        let svg = dir.join("a.svg");
        fs::write(
            &svg,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>"#,
        )
        .unwrap();
        assert!(fetch(svg.to_str().unwrap()).is_err());
        let _ = fs::remove_file(pixels.path);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stale_results_keep_files_that_current_images_need() {
        let path = Path::new("/cache/just-whisper/images/0123456789abcdef-2x2.rgba");
        let mut shown = CardImage::loading("https://a.example/k.jpg".into());
        assert!(in_use([&shown], path));
        shown.resolve(Ok(Pixels {
            path: path.to_owned(),
            width: 2,
            height: 2,
        }));
        assert!(in_use([&shown], path));
        assert!(!in_use([&shown], Path::new("/cache/other.rgba")));
        assert!(!in_use([], path));
    }

    #[test]
    fn concurrent_fetches_of_one_image_all_succeed() {
        let dir = std::env::temp_dir().join(format!("jw-images-race-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let png = dir.join("same.png");
        let pixbuf =
            gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 900, 700).unwrap();
        pixbuf.fill(0xcc3366ff);
        pixbuf.savev(&png, "png", &[]).unwrap();
        let url = png.to_str().unwrap().to_owned();
        let results: Vec<_> = (0..8)
            .map(|_| {
                let url = url.clone();
                std::thread::spawn(move || fetch(&url))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        let path = results[0].as_ref().unwrap().path.clone();
        for result in &results {
            assert_eq!(result.as_ref().unwrap().path, path);
        }
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 900 * 700 * 4);
        assert!(
            bytes
                .chunks(4)
                .all(|pixel| pixel == [0xcc, 0x33, 0x66, 0xff])
        );
        let stem = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let leftovers = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with(&stem) && name.ends_with(".part"))
            .count();
        assert_eq!(leftovers, 0);
        let _ = fs::remove_file(path);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore = "Downloads from the internet"]
    fn real_page_preview_and_direct_image() {
        for url in [
            "https://commons.wikimedia.org/wiki/File:Cat_November_2010-1a.jpg",
            "https://upload.wikimedia.org/wikipedia/commons/4/4d/Cat_November_2010-1a.jpg",
        ] {
            let pixels = fetch(url).unwrap_or_else(|error| panic!("{url}: {error:#}"));
            eprintln!("{url} -> {}x{}", pixels.width, pixels.height);
            assert!(pixels.width > 100 && pixels.height > 100);
            let _ = fs::remove_file(pixels.path);
        }
    }
}
