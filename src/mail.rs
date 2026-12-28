//! Источник писем: уведомления Outlook из центра уведомлений Windows.
use std::collections::HashSet;
use std::time::Duration;
use windows::Foundation::DateTime;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::UI::Notifications::{Management::*, *};

const POLL: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mail {
    pub sender: String,
    pub subject: String,
    pub body: String,
    pub time: String,
    ticks: i64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status { Ok, NoAccess, Failed }

/// Строки уведомления Outlook идут так: отправитель, тема, начало письма.
fn from_lines(lines: Vec<String>, ticks: i64) -> Option<Mail> {
    let mut it = lines.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let sender = it.next()?;
    let subject = it.next().unwrap_or_default();
    let body = it.collect::<Vec<_>>().join("\n");
    Some(Mail { sender, subject, body, time: local_time(ticks), ticks })
}

#[cfg(test)]
pub fn sample(sender: &str, subject: &str, body: &str) -> Mail {
    from_lines(vec![sender.into(), subject.into(), body.into()], 134_429_143_650_000_000).unwrap()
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

fn read_one(n: &UserNotification, app: &str) -> windows::core::Result<Option<(u32, i64, Vec<String>)>> {
    if !n.AppInfo()?.AppUserModelId()?.to_string().to_lowercase().contains(app) {
        return Ok(None);
    }
    let DateTime { UniversalTime: ticks } = n.CreationTime()?;
    let binding = n.Notification()?.Visual()?.GetBinding(&KnownNotificationBindings::ToastGeneric()?)?;
    let mut lines = Vec::new();
    for t in binding.GetTextElements()? {
        lines.push(t.Text()?.to_string());
    }
    Ok(Some((n.Id()?, ticks, lines)))
}

/// Опрашивает уведомления в отдельном потоке. Событие NotificationChanged
/// недоступно программам без MSIX-пакета, поэтому используется опрос.
pub fn watch(app: String, mut on_change: impl FnMut(Status, Vec<Mail>) + Send + 'static) {
    std::thread::spawn(move || {
        let mut seen: HashSet<(u32, i64)> = HashSet::new();
        let mut last = None;
        loop {
            let (status, mails) = match poll(&app, &mut seen) {
                Ok(Some(m)) => (Status::Ok, m),
                Ok(None) => (Status::NoAccess, vec![]),
                Err(_) => (Status::Failed, vec![]),
            };
            if last != Some(status) || !mails.is_empty() {
                last = Some(status);
                on_change(status, mails);
            }
            std::thread::sleep(POLL);
        }
    });
}

fn poll(app: &str, seen: &mut HashSet<(u32, i64)>) -> windows::core::Result<Option<Vec<Mail>>> {
    let listener = UserNotificationListener::Current()?;
    if listener.GetAccessStatus()? != UserNotificationListenerAccessStatus::Allowed
        && listener.RequestAccessAsync()?.join()? != UserNotificationListenerAccessStatus::Allowed {
        return Ok(None);
    }
    let mut current = HashSet::new();
    let mut fresh = Vec::new();
    for n in listener.GetNotificationsAsync(NotificationKinds::Toast)?.join()? {
        // Чужое или повреждённое уведомление не должно мешать остальным.
        let Ok(Some((id, ticks, lines))) = read_one(&n, app) else { continue };
        current.insert((id, ticks));
        if !seen.contains(&(id, ticks)) {
            fresh.extend(from_lines(lines, ticks));
        }
    }
    *seen = current;
    fresh.sort_by_key(|m| m.ticks);
    Ok(Some(fresh))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(v: &[&str]) -> Vec<String> { v.iter().map(|x| x.to_string()).collect() }

    #[test]
    fn splits_sender_subject_body() {
        let m = from_lines(s(&["Анна", "Отчёт", "Привет", "ещё"]), 0).unwrap();
        assert_eq!((m.sender.as_str(), m.subject.as_str(), m.body.as_str()), ("Анна", "Отчёт", "Привет\nещё"));
    }

    #[test]
    fn tolerates_missing_lines() {
        assert!(from_lines(s(&["", "  "]), 0).is_none());
        let m = from_lines(s(&["Анна"]), 0).unwrap();
        assert!(m.subject.is_empty() && m.body.is_empty());
    }

    #[test]
    fn formats_time() {
        assert_eq!(local_time(133_800_000_000_000_000).len(), "01.01 00:00".len());
    }
}
