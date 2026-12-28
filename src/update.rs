//! Обновление с GitHub: скачать новый exe из последнего релиза, проверить и подменить текущий.
use crate::settings;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{h, Result, HSTRING};
use windows::Data::Json::JsonObject;
use windows::Foundation::Uri;
use windows::Security::Cryptography::Core::{HashAlgorithmNames, HashAlgorithmProvider};
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Storage::Streams::{DataReader, IBuffer};
use windows::Web::Http::Filters::{HttpBaseProtocolFilter, HttpCacheReadBehavior};
use windows::Web::Http::HttpClient;
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/EvhenKorolov/outlook-widget/releases/latest";
/// Файл берём только из релизов этого проекта, что бы ни было написано в ответе.
const FILES: &str = "https://github.com/EvhenKorolov/outlook-widget/releases/download/";
const ASSET: &str = "outlook-widget.exe";
const EVERY: Duration = Duration::from_secs(6 * 3600);
const RETRY: Duration = Duration::from_secs(30 * 60);

/// Версия, которая уже лежит на диске и ждёт перезапуска.
static READY: Mutex<Option<String>> = Mutex::new(None);

pub fn auto() -> bool { settings::get("AutoUpdate").unwrap_or(1) != 0 }

struct Release { version: String, url: String, sha256: String }

fn bad(text: &str) -> windows::core::Error { windows::core::Error::new(E_FAIL, text) }

fn numbers(version: &str) -> Option<Vec<u32>> {
    let v: Vec<u32> = version.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    (v.len() == 3).then_some(v)
}

fn newer(candidate: &str, current: &str) -> bool {
    matches!((numbers(candidate), numbers(current)), (Some(a), Some(b)) if a > b)
}

fn parse(json: &str) -> Result<Release> {
    let o = JsonObject::Parse(&HSTRING::from(json))?;
    let tag = o.GetNamedString(h!("tag_name"))?.to_string();
    let version = tag.trim_start_matches('v').to_string();
    if numbers(&version).is_none() { return Err(bad("непонятный номер версии")); }
    let assets = o.GetNamedArray(h!("assets"))?;
    for i in 0..assets.Size()? {
        let a = assets.GetObjectAt(i)?;
        if a.GetNamedString(h!("name"))? != ASSET { continue; }
        let url = a.GetNamedString(h!("browser_download_url"))?.to_string();
        let digest = a.GetNamedString(h!("digest"))?.to_string();
        let sha256 = digest.strip_prefix("sha256:").ok_or_else(|| bad("нет контрольной суммы"))?.to_lowercase();
        if !url.starts_with(FILES) { return Err(bad("чужой адрес файла")); }
        return Ok(Release { version, url, sha256 });
    }
    Err(bad("в релизе нет файла"))
}

fn get(url: &str) -> Result<IBuffer> {
    let filter = HttpBaseProtocolFilter::new()?;
    filter.CacheControl()?.SetReadBehavior(HttpCacheReadBehavior::MostRecent)?;
    let client = HttpClient::Create(&filter)?;
    client.DefaultRequestHeaders()?.UserAgent()?.TryParseAdd(h!("outlook-widget"))?;
    let answer = client.GetAsync(&Uri::CreateUri(&HSTRING::from(url))?)?.join()?;
    answer.EnsureSuccessStatusCode()?.Content()?.ReadAsBufferAsync()?.join()
}

fn bytes(b: &IBuffer) -> Result<Vec<u8>> {
    let mut v = vec![0; b.Length()? as usize];
    DataReader::FromBuffer(b)?.ReadBytes(&mut v)?;
    Ok(v)
}

/// Содержимое exe, если контрольная сумма совпала.
fn verified(b: &IBuffer, sha256: &str) -> Result<Vec<u8>> {
    let hash = HashAlgorithmProvider::OpenAlgorithm(&HashAlgorithmNames::Sha256()?)?.HashData(b)?;
    if CryptographicBuffer::EncodeToHexString(&hash)? != sha256 { return Err(bad("файл скачался с ошибкой")); }
    let v = bytes(b)?;
    if !v.starts_with(b"MZ") { return Err(windows::core::Error::new(E_INVALIDARG, "это не программа")); }
    Ok(v)
}

/// Текущий exe и соседние имена для старой и новой версии.
fn paths() -> std::io::Result<(PathBuf, PathBuf, PathBuf)> {
    let exe = std::env::current_exe()?;
    Ok((exe.with_extension("old"), exe.with_extension("new"), exe))
}

/// Работающий exe нельзя перезаписать, но можно переименовать.
fn replace(content: &[u8]) -> std::io::Result<()> {
    let (old, new, exe) = paths()?;
    std::fs::write(&new, content)?;
    std::fs::rename(&exe, &old)?;
    std::fs::rename(&new, &exe).inspect_err(|_| { let _ = std::fs::rename(&old, &exe); })
}

/// Ставит обновление, если оно есть. Возвращает версию, которая ждёт перезапуска.
pub fn run() -> Result<Option<String>> {
    let mut ready = READY.lock().unwrap();
    if ready.is_none() {
        let text = String::from_utf8(bytes(&get(LATEST)?)?).map_err(|_| bad("непонятный ответ"))?;
        let r = parse(&text)?;
        if newer(&r.version, VERSION) {
            let content = verified(&get(&r.url)?, &r.sha256)?;
            replace(&content).map_err(|e| bad(&e.to_string()))?;
            *ready = Some(r.version);
        }
    }
    Ok(ready.clone())
}

/// Проверяет обновления в фоне. `ready` вызывается раз в минуту, пока программа не перезапустится.
pub fn watch(ready: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(10));
        // Прежняя версия к этому времени уже завершилась.
        if let Ok((old, new, _)) = paths() {
            let _ = std::fs::remove_file(old);
            let _ = std::fs::remove_file(new);
        }
        let mut next = Instant::now();
        loop {
            if auto() && Instant::now() >= next {
                next = Instant::now() + if run().is_ok() { EVERY } else { RETRY };
            }
            if READY.lock().unwrap().is_some() { ready(); }
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(url: &str, digest: &str) -> String {
        format!(r#"{{"tag_name":"v1.2.3","assets":[{{"name":"x.txt"}},
            {{"name":"outlook-widget.exe","browser_download_url":"{url}","digest":{digest}}}]}}"#)
    }

    #[test]
    fn compares_versions_as_numbers() {
        assert!(newer("0.10.0", "0.9.9") && newer("1.0.0", "0.9.9"));
        assert!(!newer("0.3.0", "0.3.0") && !newer("0.2.9", "0.3.0"));
        assert!(!newer("1.0", "0.3.0") && !newer("1.0.0-beta", "0.3.0"));
    }

    #[test]
    fn accepts_only_own_release_with_checksum() {
        let own = format!("{FILES}v1.2.3/{ASSET}");
        let r = parse(&json(&own, r#""sha256:AB""#)).unwrap();
        assert_eq!((r.version.as_str(), r.url.as_str(), r.sha256.as_str()), ("1.2.3", own.as_str(), "ab"));
        assert!(parse(&json("https://example.com/outlook-widget.exe", r#""sha256:ab""#)).is_err());
        assert!(parse(&json(&own, "null")).is_err());
        assert!(parse(r#"{"tag_name":"v1.2.3","assets":[]}"#).is_err());
        assert!(parse("<html>").is_err());
    }

    #[test]
    fn rejects_damaged_file() {
        let buf = |b: &[u8]| CryptographicBuffer::CreateFromByteArray(b).unwrap();
        let sum = "97d2eb4d6b7ee7dfdc8a5ea1f1e4ec0f4a2f0b1fdc1ac24ae4ff6a0d4a9e3d36";
        assert!(verified(&buf(b"MZ"), sum).is_err());
        let hash = |b: &[u8]| CryptographicBuffer::EncodeToHexString(&HashAlgorithmProvider::OpenAlgorithm(
            &HashAlgorithmNames::Sha256().unwrap()).unwrap().HashData(&buf(b)).unwrap()).unwrap().to_string();
        assert_eq!(hash(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(verified(&buf(b"MZ"), &hash(b"MZ")).unwrap(), b"MZ");
        assert!(verified(&buf(b"abc"), &hash(b"abc")).is_err());
    }
}
