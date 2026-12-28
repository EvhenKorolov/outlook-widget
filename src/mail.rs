//! Источник писем: уведомления Outlook из центра уведомлений Windows.
use std::collections::HashSet;
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Foundation::DateTime;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::UI::Notifications::{Management::*, *};

const POLL: Duration = Duration::from_secs(2);
/// Уведомление, исчезнувшее раньше, могло просто погаснуть, а не быть прочитанным.
const SHORT: i64 = 60;

/// Номер и время уведомления: номера Windows выдаёт повторно.
pub type Key = (u32, i64);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mail {
    pub sender: String,
    pub subject: String,
    pub body: String,
    pub time: String,
    pub key: Key,
}

/// Уведомление пропало из центра уведомлений. `short`: почти сразу после появления.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gone { pub key: Key, pub short: bool }

#[derive(Default)]
pub struct Changes { pub fresh: Vec<Mail>, pub gone: Vec<Gone> }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status { Ok, NoAccess, Failed }

/// Строки уведомления Outlook идут так: отправитель, тема, начало письма.
fn from_lines(lines: Vec<String>, key: Key) -> Option<Mail> {
    let mut it = lines.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let sender = it.next()?;
    let subject = it.next().unwrap_or_default();
    let body = it.collect::<Vec<_>>().join("\n");
    Some(Mail { sender, subject, body, time: local_time(key.1), key })
}

#[cfg(test)]
pub fn sample(sender: &str, subject: &str, body: &str) -> Mail {
    from_lines(vec![sender.into(), subject.into(), body.into()], (0, 134_429_143_650_000_000)).unwrap()
}

fn local_time(ticks: i64) -> String {
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut t) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err()
            || SystemTimeToTzSpecificLocalTime(None, &utc, &mut t).is_err() {
            return String::new();
        }
    }
    format!("{:02}.{:02} {:02}:{:02}", t.wDay, t.wMonth, t.wHour, t.wMinute)
}

fn read_one(n: &UserNotification, app: &str) -> windows::core::Result<Option<(Key, Vec<String>)>> {
    if !n.AppInfo()?.AppUserModelId()?.to_string().to_lowercase().contains(app) {
        return Ok(None);
    }
    let DateTime { UniversalTime: ticks } = n.CreationTime()?;
    let binding = n.Notification()?.Visual()?.GetBinding(&KnownNotificationBindings::ToastGeneric()?)?;
    let mut lines = Vec::new();
    for t in binding.GetTextElements()? {
        lines.push(t.Text()?.to_string());
    }
    Ok(Some(((n.Id()?, ticks), lines)))
}

/// Опрашивает уведомления в отдельном потоке. Событие NotificationChanged
/// недоступно программам без MSIX-пакета, поэтому используется опрос.
pub fn watch(app: String, mut on_change: impl FnMut(Status, Changes) + Send + 'static) {
    std::thread::spawn(move || {
        let mut seen = HashSet::new();
        let mut last = None;
        loop {
            let (status, changes) = match poll(&app, &mut seen) {
                Ok(Some(m)) => (Status::Ok, m),
                Ok(None) => (Status::NoAccess, Changes::default()),
                Err(_) => (Status::Failed, Changes::default()),
            };
            if last != Some(status) || !changes.fresh.is_empty() || !changes.gone.is_empty() {
                last = Some(status);
                on_change(status, changes);
            }
            std::thread::sleep(POLL);
        }
    });
}

/// Убирает уведомление из центра уведомлений, чтобы после перезапуска письмо не появилось снова.
pub fn dismiss((id, _): Key) {
    std::thread::spawn(move || UserNotificationListener::Current().and_then(|l| l.RemoveNotification(id)));
}

/// Текущее время в тех же единицах, что у уведомлений: сотни наносекунд с 1601 года.
fn now() -> i64 {
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    (unix.as_nanos() / 100) as i64 + 116_444_736_000_000_000
}

fn vanished(seen: &HashSet<Key>, current: &HashSet<Key>, now: i64) -> Vec<Gone> {
    seen.difference(current).map(|&key| Gone { key, short: now - key.1 < SHORT * 10_000_000 }).collect()
}

fn poll(app: &str, seen: &mut HashSet<Key>) -> windows::core::Result<Option<Changes>> {
    let listener = UserNotificationListener::Current()?;
    if listener.GetAccessStatus()? != UserNotificationListenerAccessStatus::Allowed
        && listener.RequestAccessAsync()?.join()? != UserNotificationListenerAccessStatus::Allowed {
        return Ok(None);
    }
    let mut current = HashSet::new();
    let mut fresh = Vec::new();
    for n in listener.GetNotificationsAsync(NotificationKinds::Toast)?.join()? {
        // Чужое или повреждённое уведомление не должно мешать остальным.
        let Ok(Some((key, lines))) = read_one(&n, app) else { continue };
        current.insert(key);
        if !seen.contains(&key) {
            fresh.extend(from_lines(lines, key));
        }
    }
    let gone = vanished(seen, &current, now());
    *seen = current;
    fresh.sort_by_key(|m| m.key.1);
    Ok(Some(Changes { fresh, gone }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(v: &[&str]) -> Vec<String> { v.iter().map(|x| x.to_string()).collect() }

    #[test]
    fn splits_sender_subject_body() {
        let m = from_lines(s(&["Анна", "Отчёт", "Привет", "ещё"]), (1, 0)).unwrap();
        assert_eq!((m.sender.as_str(), m.subject.as_str(), m.body.as_str()), ("Анна", "Отчёт", "Привет\nещё"));
    }

    #[test]
    fn tolerates_missing_lines() {
        assert!(from_lines(s(&["", "  "]), (1, 0)).is_none());
        let m = from_lines(s(&["Анна"]), (1, 0)).unwrap();
        assert!(m.subject.is_empty() && m.body.is_empty());
    }

    #[test]
    fn notices_vanished_notifications() {
        let sec = 10_000_000;
        let seen = HashSet::from([(1, 0), (2, 95 * sec), (3, 0)]);
        let mut gone = vanished(&seen, &HashSet::from([(3, 0), (4, 0)]), 100 * sec);
        gone.sort_by_key(|g| g.key);
        assert_eq!(gone, [Gone { key: (1, 0), short: false }, Gone { key: (2, 95 * sec), short: true }]);
        assert!(now() > 134_000_000_000_000_000);
    }

    #[test]
    fn formats_time() {
        assert_eq!(local_time(133_800_000_000_000_000).len(), "01.01 00:00".len());
    }
}
