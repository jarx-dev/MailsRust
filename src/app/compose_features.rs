use chrono::{Datelike, Days, Local, NaiveDateTime};
use std::path::PathBuf;

fn attachment_target(path: PathBuf, preview: bool) -> std::io::Result<PathBuf> {
    if !preview { return Ok(path); }
    let name = path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
    crate::app::copy_for_preview(&path, name)
}

pub(super) fn open_attachment(file: String, preview: bool) {
    std::thread::spawn(move || {
        let target = match attachment_target(PathBuf::from(file), preview) {
            Ok(target) => target,
            Err(error) => {
                crate::diag::log(format!("attachment preview copy failed: {error}"));
                return;
            }
        };
        crate::app::open_with_windows(&target);
    });
}

#[test]
fn selected_attachment_edits_reach_the_snapshot_but_preview_edits_cannot() {
    let source = std::env::temp_dir().join(format!("poczta-{}.txt", getrandom::u64().unwrap()));
    std::fs::write(&source, b"old").unwrap();
    std::fs::write(attachment_target(source.clone(), false).unwrap(), b"edited").unwrap();
    assert_eq!(std::fs::read(&source).unwrap(), b"edited");
    let preview = attachment_target(source.clone(), true).unwrap();
    assert_ne!(preview, source);
    assert!(std::fs::write(&preview, b"unexpected").is_err());
    assert_eq!(std::fs::read(&source).unwrap(), b"edited");
    std::fs::remove_file(source).unwrap();
}

pub(super) fn preset(monday: bool) -> Option<NaiveDateTime> {
    let today = Local::now().date_naive();
    let days = if monday { 7 - today.weekday().num_days_from_monday() } else { 1 };
    today.checked_add_days(Days::new(u64::from(days)))?.and_hms_opt(8, 0, 0)
}

pub(super) fn first_recipient(list: &str) -> (String, String) {
    crate::net::recipient_mailboxes(list).ok().and_then(|recipients| recipients.into_iter().next())
        .map(|recipient| (recipient.name.unwrap_or_default(), recipient.email.to_string()))
        .unwrap_or_default()
}

pub(super) fn may_reveal_bcc(headers: Option<&(String, String)>, sender: &str, recipients: usize) -> bool {
    recipients > 1 && headers.is_some_and(|(to, cc)| {
        !crate::phish::addressed_to(to, sender) && !crate::phish::addressed_to(cc, sender)
    })
}

pub(super) struct Variables<'a> {
    pub name: &'a str,
    pub email: &'a str,
    pub my_name: &'a str,
    pub date: &'a str,
}

pub(super) fn expand(template: &str, values: &Variables<'_>) -> String {
    let mut remaining = template;
    let mut result = String::new();
    while let Some((before, after)) = remaining.split_once('{') {
        result.push_str(before);
        let Some((key, rest)) = after.split_once('}') else {
            result.push('{');
            result.push_str(after);
            return result;
        };
        let value = match key {
            "first_name" => values.name.split_once(',').map_or(values.name, |(_, given)| given)
                .split_whitespace().next().unwrap_or_default(),
            "name" => values.name,
            "email" => values.email,
            "my_name" => values.my_name,
            "date" => values.date,
            _ => "",
        };
        if value.is_empty() {
            result.push('{');
            result.push_str(key);
            result.push('}');
        } else {
            result.push_str(value);
        }
        remaining = rest;
    }
    result.push_str(remaining);
    result
}

pub(super) fn unresolved(text: &str) -> bool {
    ["{first_name}", "{name}", "{email}", "{my_name}", "{date}"].iter().any(|key| text.contains(key))
}

pub(super) fn own_text(body: &str, html: Option<&str>) -> String {
    if let Some(html) = html {
        let doc = scraper::Html::parse_fragment(html);
        let mut text = String::new();
        for node in doc.root_element().descendants() {
            if node.ancestors().filter_map(scraper::ElementRef::wrap).any(|el| {
                matches!(el.value().name(), "blockquote" | "script" | "style")
                    || el.value().classes().any(|c| matches!(c, "pz-sig" | "pz-quote"))
            }) {
                continue;
            }
            if let Some(value) = node.value().as_text() {
                text.push_str(value);
            } else if node.value().as_element().is_some_and(|el| {
                matches!(el.name(), "address" | "br" | "div" | "li" | "p" | "section" | "td" | "th")
            }) {
                text.push('\n');
            }
        }
        text
    } else {
        // Native editor text is the editable body. A heading or "-- " may be the user's own prose.
        body.lines().filter(|line| !line.trim_start().starts_with('>')).collect::<Vec<_>>().join("\n")
    }
}

pub(super) fn mentions_attachment(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.split(['.', '!', '?', '\n']).any(|line| {
        let words: Vec<_> = line.split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty()).collect();
        words.iter().enumerate().any(|(i, word)| {
            let before = &words[i.saturating_sub(3)..i];
            let after = words.get(i + 1).copied();
            let explicit = matches!(*word, "attach" | "attached" | "enclose" | "enclosed" | "załączam" | "załączyłem" | "załączyłam" | "załączeniu" | "załączniku");
            let noun = matches!(*word, "attachment" | "attachments" | "załącznik" | "załączniki")
                && before.iter().any(|w| matches!(*w, "see" | "find" | "przesyłam" | "przesyłamy" | "wysyłam" | "wysyłamy"));
            (explicit || noun)
                && !before.iter().any(|w| matches!(*w, "not" | "no" | "without" | "you" | "your" | "nie" | "bez" | "twój" | "twojego"))
                && !matches!(after, Some("you" | "needed" | "required"))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachments_refer_to_the_writers_own_text() {
        assert!(mentions_attachment("W załączeniu przesyłam fakturę."));
        assert!(mentions_attachment("Please see attached invoice."));
        assert!(mentions_attachment("Please see the attachment."));
        assert!(mentions_attachment("Nie mam uwag. Przesyłam załącznik."));
        assert!(!mentions_attachment("Do not attach anything."));
        assert!(!mentions_attachment("Nie załączam zestawienia."));
        assert!(!mentions_attachment(&own_text("Dziękuję\n> Załączam fakturę", None)));
        assert!(!mentions_attachment(&own_text("", Some("<p>Dziękuję</p><div class=\"pz-sig\">załączam</div><div class=\"pz-quote\">attached</div>"))));
        assert!(mentions_attachment(&own_text("", Some("<div>Za<strong>łącz</strong>am plik.</div>"))));
        assert!(unresolved(&own_text("", Some("<div>{first_<b>name</b>}</div>"))));
    }

    #[test]
    fn template_leaves_unavailable_values_visible() {
        let data = Variables { name: "Jan Kowalski", email: "", my_name: "Ewa", date: "2026-12-20" };
        let text = expand("Dzień dobry {first_name}, {email}. {my_name} {date}", &data);
        assert_eq!(text, "Dzień dobry Jan, {email}. Ewa 2026-12-20");
        assert!(unresolved(&text));
    }

    #[test]
    fn template_reads_a_quoted_recipient_as_one_person() {
        let (name, email) = first_recipient("\"Doe, Jane\" <jane@example.test>; alex@example.test");
        assert_eq!(name, "Doe, Jane");
        assert_eq!(email, "jane@example.test");
        assert_eq!(first_recipient("alex@example.test").0, "");
        assert_eq!(expand("Hi {first_name}", &Variables { name: &name, email: &email, my_name: "", date: "" }), "Hi Jane");
        let (_, email) = first_recipient(r#""Studio 24\"" <a@outside.test>, Local <b@inside.test>"#);
        assert_eq!(email, "a@outside.test");
    }

    #[test]
    fn saved_reply_headers_keep_the_bcc_warning() {
        let headers = Some(("alice@example.test".into(), "Bob <bob@example.test>".into()));
        assert!(may_reveal_bcc(headers.as_ref(), "eve@example.test", 2));
        assert!(!may_reveal_bcc(headers.as_ref(), "bob@example.test", 2));
        assert!(!may_reveal_bcc(headers.as_ref(), "eve@example.test", 1));
        assert!(!may_reveal_bcc(None, "eve@example.test", 2));
    }
}
