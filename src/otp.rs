//! One-time codes in email (logins, verification): the code itself, so the reading pane can
//! offer to copy it without hunting for it in the message.

/// "<word> code" that names a one-time code ("access code", "verification code"); a bare
/// "code" is too often a product, postal, booking or customer code.
const CODE_AFTER: [&str; 10] = ["access", "login", "sign-in", "signin", "security", "verification", "authentication", "one-time", "single-use", "2fa"];
/// "kod <word…>" / "hasło <word…>" in Polish ("kod weryfikacyjny", "hasło jednorazowe"), word starts.
const KOD_BEFORE: [&str; 8] = ["weryfikacyjn", "jednorazow", "logowania", "dostępu", "bezpieczeństwa", "potwierdzając", "autoryzacyjn", "sms"];
/// Words that name it alone. ("one-time" alone is also a one-time fee.)
const ALONE: [&str; 2] = ["passcode", "otp"];
/// Words that may stand between the phrase and the code after it ("code is: 532863", "kod
/// jednorazowy to 4821") or before it ("532863 is your verification code"). Any other word in
/// between means the number is about something else.
const AFTER_FILLERS: [&str; 3] = ["is", "to", "jest"];
const BEFORE_FILLERS: [&str; 5] = ["is", "your", "jest", "twój", "to"];
/// Codes stand near the top; a long newsletter is not read to the end every frame.
const LIMIT: usize = 4000;
/// (no "*": "****4821" is the end of a masked phone number, not a code)
const PUNCT: &str = ".,;:!?()[]{}\"'«»„”“";

/// The one-time code in an email: a standalone 4–8 digit number (also "123-456"), or 6–8
/// capitals and digits, right after or before a phrase like "verification code" or "kod
/// jednorazowy". The subject and the text (up to a quoted earlier email) are read apart. When
/// two different values qualify, there is no code: a wrong one copied is worse than none.
pub fn find(subject: &str, body: &str) -> Option<String> {
    let body = head(body);
    let own: usize = body.split_inclusive('\n').take_while(|l| !crate::signature::quote_start(l)).map(str::len).sum();
    let mut found = Vec::new();
    near_phrases(head(subject), &mut found);
    near_phrases(&body[..own], &mut found);
    if found.len() == 1 {
        found.pop()
    } else {
        None
    }
}

/// The start of the text, up to `LIMIT`, without a word the limit cuts (it would read as a
/// shorter code).
fn head(s: &str) -> &str {
    if s.len() <= LIMIT {
        return s;
    }
    let mut end = LIMIT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    let s = &s[..end];
    s.rfind(char::is_whitespace).map_or("", |i| &s[..i])
}

fn is(w: &str, list: &[&str]) -> bool {
    list.iter().any(|k| w.eq_ignore_ascii_case(k))
}

fn starts(w: &str, list: &[&str]) -> bool {
    list.iter().any(|p| w.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p)))
}

fn near_phrases(text: &str, found: &mut Vec<String>) {
    // (each word, whether it ends a sentence (the code is in the phrase's sentence) and whether
    // a line ends after it (a phrase is on one line; its code may be on the next))
    let words: Vec<(&str, bool, bool)> = text
        .split_whitespace()
        // "weryfikacyjny:532863" is two words ("18:12" and "https://host:8443" stay one)
        .flat_map(|w| match w.split_once(':') {
            Some((l, r)) if !l.is_empty() && l.chars().all(char::is_alphabetic) => [l, r],
            _ => [w, ""],
        })
        // (before the offsets below: the "" above is not a part of `text`)
        .filter(|w| !w.is_empty())
        .map(|w| {
            let end = w.as_ptr() as usize - text.as_ptr() as usize + w.len();
            let line = text[end..].chars().take_while(|c| c.is_whitespace()).any(|c| c == '\n');
            let sentence = w.trim_end_matches(['"', '\'', '”', '»', ')']).ends_with(['.', '!', '?']);
            (w.trim_matches(|c: char| PUNCT.contains(c)), sentence, line)
        })
        .filter(|(w, _, _)| !w.is_empty())
        .collect();
    let digits = |w: &str| w.bytes().all(|b| b.is_ascii_digit());
    // (a second group of the same number: "4829 1337", "4829 - 1337")
    let group = |n: Option<&(&str, bool, bool)>| n.is_some_and(|n| digits(n.0) || ["-", "–", "—"].contains(&n.0));
    for (i, &(w, _, _)) in words.iter().enumerate() {
        // the phrase's first and last word ("one-time password" too, a "one-time fee" not), in
        // one sentence and line ("…denied access. Code 4031 …" is not an access code)
        let joined = |k: usize| !words[k].1 && !words[k].2;
        let after_word = |list: &[&str]| i > 0 && joined(i - 1) && is(words[i - 1].0, list);
        let span = if (is(w, &["code", "codes"]) && after_word(&CODE_AFTER)) || (is(w, &["password"]) && after_word(&["one-time", "single-use"])) {
            (i - 1, i)
        } else if is(w, &["kod", "kodu", "kodem", "kody", "hasło"]) && joined(i) && words.get(i + 1).is_some_and(|n| starts(n.0, &KOD_BEFORE)) {
            (i, i + 1)
        } else if is(w, &ALONE) {
            (i, i)
        } else {
            continue;
        };
        // after: "code is: 532863", but not half of a number in groups
        let mut rest = words[span.1 + 1..].iter().skip_while(|&&(n, end, _)| !end && is(n, &AFTER_FILLERS));
        let after = rest.next().filter(|n| !words[span.1].1 && !(!n.1 && group(rest.next())));
        // before: "532863 is your code", with "is" between (not the end of the line above,
        // not the second half of a number in groups)
        let back = || words[..span.0].iter().rev();
        let between = back().take_while(|&&(n, end, _)| !end && is(n, &BEFORE_FILLERS)).count();
        let verb = back().take(between).any(|n| is(n.0, &AFTER_FILLERS));
        let before = back().nth(between).filter(|n| verb && !n.1 && !group(back().nth(between + 1)));
        for c in after.into_iter().chain(before).filter_map(|n| code(n.0)) {
            if !found.contains(&c) {
                found.push(c);
            }
        }
    }
}

fn code(w: &str) -> Option<String> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if digits(w) {
        let year = w.len() == 4 && (w.starts_with("19") || w.starts_with("20"));
        return ((4..=8).contains(&w.len()) && !year).then(|| w.to_string());
    }
    // "123-456": two equal halves (not a postcode "80-180" or a date "02-12-2026")
    if let Some((a, b)) = w.split_once('-') {
        let halves = digits(a) && digits(b) && (3..=4).contains(&a.len()) && a.len() == b.len();
        return halves.then(|| format!("{a}{b}"));
    }
    let b = w.as_bytes();
    // (not a masked number "XXXX4821")
    let caps = (6..=8).contains(&b.len())
        && !w.contains("XX")
        && b.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && b.iter().any(u8::is_ascii_uppercase)
        && b.iter().filter(|c| c.is_ascii_digit()).count() >= 2;
    caps.then(|| w.to_string())
}

#[cfg(test)]
mod tests {
    use super::find;

    #[test]
    fn finds_codes() {
        let cf = "Your Cloudflare Access code\n532863\nThis code expires after 10 minutes or if you request a new code.\n\
                  Prefer not to use the code?\nCopyright © Cloudflare, Inc. 101 Townsend Street, San Francisco, CA 94107";
        assert_eq!(find("Cloudflare Access login code for example.com", cf).as_deref(), Some("532863"));
        assert_eq!(find("Weryfikacja", "Twój kod jednorazowy to: 4821.").as_deref(), Some("4821"));
        assert_eq!(find("Sign in", "123-456 is your verification code").as_deref(), Some("123456"));
        assert_eq!(find("Login", "Your security code: A7K2QX").as_deref(), Some("A7K2QX"));
        assert_eq!(find("Logowanie", "Kod weryfikacyjny:532863").as_deref(), Some("532863"));
        assert_eq!(find("Amazon", "Your one-time password is 532863").as_deref(), Some("532863"));
        // a number in the subject is not paired with a phrase in the text
        assert_eq!(find("Zamówienie nr 123456", "Twój kod dostępu: 987654").as_deref(), Some("987654"));
        // an order number further away does not count
        assert_eq!(find("Sign in", "Hi, your order 55123 needs a check. Verification code: 902211").as_deref(), Some("902211"));
        assert_eq!(find("Potwierdzenie", "Zamówienie 48213 gotowe. Kod dostępu: 739201").as_deref(), Some("739201"));
        assert_eq!(find("Your verification code (request 784261)", "Your verification code: 532863").as_deref(), Some("532863"));
        assert_eq!(find("Microsoft", "Your single-use code is: 482913").as_deref(), Some("482913"));
        assert_eq!(find("Bank", "Hasło jednorazowe: 4821-9031").as_deref(), Some("48219031"));
        assert_eq!(find("Zoom", "Meeting ID: 848 2913 3712\nPasscode: 927384").as_deref(), Some("927384"));
        assert_eq!(find("Login", "Zgłoszenie 845201. Twój kod jednorazowy to 532863.").as_deref(), Some("532863"));
        assert_eq!(find("Login", "Zgłoszenie 845201 twój kod jednorazowy to 532863.").as_deref(), Some("532863"));
        assert_eq!(find("", "532863 is your verification code.").as_deref(), Some("532863"));
    }

    #[test]
    fn leaves_ordinary_mail_alone() {
        // no phrase about a one-time code
        assert_eq!(find("Faktura 2026/11", "Kwota 1234,56 zł, zamówienie 88231, tel. 600 100 200"), None);
        assert_eq!(find("Re: barcode", "Line 1275 in the decoder"), None);
        assert_eq!(find("", "Code review: line 1275 needs changes"), None);
        assert_eq!(find("Order shipped", "Ship to: Main St, CA. ZIP code: 94107"), None);
        assert_eq!(find("Kontakt", "Biuro, kod pocztowy 00-950, tel. 22 6543210"), None);
        assert_eq!(find("Zamówienie", "Product code: 837431, kod produktu 5901234"), None);
        assert_eq!(find("Zamówienie nr 48213 - weryfikacja płatności", "Prosimy o weryfikację płatności."), None);
        assert_eq!(find("", "Your identity has been verified. Reference: 4821309"), None);
        assert_eq!(find("", "Request ID: 784261.\nUse this code to sign in: 532863."), None);
        assert_eq!(find("", "Verify your account at https://example.test:8443"), None);
        // near the phrase, but a year, a time, a date and a postcode
        assert_eq!(find("", "Verification code sent 2024 at 18:12 on 02-12-2026 to 80-180"), None);
        // the code of a quoted earlier email
        assert_eq!(find("Re: login", "I got in, thanks.\n\n> Your verification code: 532863"), None);
        assert_eq!(find("Re: Logowanie", "Dzięki.\n\n-----Original Message-----\nYour verification code: 532863"), None);
        assert_eq!(find("Re: login", "Thanks, it worked.\nOn Tue, Alex wrote:\nYour verification code: 532863"), None);
        // a number not right next to the phrase
        assert_eq!(find("Your verification code for order 573829", "Enter this number on the checkout page:\n847216"), None);
        // "one-time" or "confirmation" about something else
        assert_eq!(find("Oferta", "Jednorazowa opłata aktywacyjna 1500 zł, abonament 49 zł."), None);
        assert_eq!(find("Invoice", "One-time payment 2500 USD received."), None);
        assert_eq!(find("Your flight", "Your confirmation code is ABC123. Flight 1234."), None);
        // the next sentence, the line above, a code in groups
        assert_eq!(find("", "Never share your verification code.\n\n1234 Main Street, Springfield"), None);
        assert_eq!(find("Zoom", "Meeting ID: 848 2913 3712\nPasscode: 3kT9pZ"), None);
        assert_eq!(find("", "Card ending 4821\nYour security code has been updated."), None);
        assert_eq!(find("", "Nr klienta 48291034\nTwój kod weryfikacyjny został wysłany SMS-em."), None);
        assert_eq!(find("", "Your verification code is 4829 1337"), None);
        assert_eq!(find("", "4829 1337 is your verification code."), None);
        assert_eq!(find("", "Your temporary access code is 4829 - 1337."), None);
        // a masked phone number, a phrase across two sentences
        assert_eq!(find("", "We sent a verification code to *******4821. Didn't get it?"), None);
        assert_eq!(find("", "We sent a one-time code to XXXX4821."), None);
        assert_eq!(find("", "We denied access. Code 4031 identifies the rule that blocked it."), None);
        assert_eq!(find("", "The portal says “You do not have access.” Code 4031 appears in the details."), None);
        assert_eq!(find("Integration alert", "Your app has lost access\nCode: 4031\nContact support."), None);
        assert_eq!(find("Guest Wi-Fi", "Your temporary access code is 4829 – 1337."), None);
    }

    #[test]
    fn two_values_mean_no_code() {
        assert_eq!(find("Login", "Twój kod jednorazowy to 532863. Kod SMS: 739201"), None);
    }

    #[test]
    fn odd_text_does_not_panic() {
        for t in ["", ":", "::", "a:", ":b", "kod:", "Code:\n", "…", "żółć: 1234", " \n\t ", "access code", "\u{a0}code\u{a0}"] {
            let _ = find(t, t);
        }
    }

    #[test]
    fn a_code_cut_by_the_limit_is_not_read() {
        // (the limit falls after "1234")
        let body = format!("{}security code 12345678", "x ".repeat((super::LIMIT - 18) / 2));
        assert_eq!(find("", &body), None);
    }
}
