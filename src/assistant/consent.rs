// Only the user's transcript reaches this parser. Never infer consent from
// model output, tool results, previous answers, or a substring of a word.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Consent {
    None,
    ApprovePending,
    Grant,
    GrantChat,
    Revoke,
    Decline,
}

fn normalized(text: &str) -> String {
    text.trim_matches(|c: char| c.is_whitespace() || ".,!:;…".contains(c))
        .replace('İ', "i")
        .to_lowercase()
        .replace('ı', "i")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn explicit(clause: &str) -> bool {
    matches!(
        clause,
        "onayliyorum"
            | "izin veriyorum"
            | "yetki veriyorum"
            | "onayim var"
            | "tam yetki veriyorum"
            | "işlemi onayliyorum"
            | "işlem yapmana izin veriyorum"
            | "onay veriyorum"
            | "tüm araçlari kullanabilirsin"
            | "tüm araçlara izin veriyorum"
            | "terminal izni veriyorum"
            | "terminal erişimine izin veriyorum"
            | "terminal kullanmana izin veriyorum"
            | "terminali kullanmana izin veriyorum"
            | "terminali kullanabilirsin"
            | "terminal kullanabilirsin"
            | "terminalden işlem yapabilirsin"
            | "değişiklik yapmana izin veriyorum"
            | "bu sohbet için onay veriyorum"
            | "bu sohbet için izin veriyorum"
            | "bu sohbet için terminal izni veriyorum"
            | "i approve"
            | "you may use the terminal"
    )
}

// Recognize withdrawals locally, even when the operator is still working.
// A trailing follow-up stays in the normal chat and cannot renew the grant.
pub(super) fn withdrawal(text: &str) -> Option<&str> {
    let (first, rest) = text
        .split_once(['.', ',', '!', ':', ';', '…'])
        .unwrap_or((text, ""));
    let clause = normalized(first);
    let clause = clause
        .trim_start_matches("lütfen ")
        .trim_end_matches(" lütfen");
    let revoke = matches!(
        clause,
        "yetkilerimi geri aliyorum"
            | "yetkileri geri aliyorum"
            | "yetkilerini geri aliyorum"
            | "yetkimi geri aliyorum"
            | "yetkiyi geri aliyorum"
            | "yetkini geri aliyorum"
            | "tüm yetkileri geri aliyorum"
            | "izinleri geri aliyorum"
            | "izinlerimi geri aliyorum"
            | "izni geri aliyorum"
            | "yetkileri geri al"
            | "yetkileri kaldir"
            | "yetkileri iptal et"
            | "yetkini kaldir"
            | "yetkin yok"
            | "araçlari kapat"
            | "izinleri kaldir"
            | "normal sohbete dön"
            | "normal sohbete geri dön"
            | "normal moda dön"
            | "normal chate dön"
            | "normal chat'e dön"
            | "normal chat'e geri dön"
            | "hydrogen'e dön"
            | "hydrogen'e geri dön"
            | "hydrogene dön"
            | "hydrojene dön"
            | "helium'a dön"
            | "helium'a geri dön"
            | "heliuma dön"
            | "helyuma dön"
            | "sadece sohbet et"
            | "revoke permissions"
            | "return to normal chat"
            | "izni geri al"
            | "tüm araçlari kapat"
            | "yetkiyi geri al"
            | "izni iptal et"
            | "onayi iptal et"
            | "izin vermiyorum"
            | "onaylamiyorum"
            | "iznimi geri aliyorum"
            | "onayimi geri aliyorum"
            | "terminal iznini iptal et"
            | "terminal iznini kaldir"
            | "terminali kapat"
            | "terminal kullanma"
            | "sadece arama yap"
            | "revoke terminal access"
    );
    revoke.then(|| rest.trim_matches(|c: char| c.is_whitespace() || ".,!:;…".contains(c)))
}

pub(super) fn parse(transcript: &str, pending: bool) -> Consent {
    if withdrawal(transcript).is_some() {
        return Consent::Revoke;
    }
    let text = normalized(transcript);
    match text.as_str() {
        "hayir" | "reddet" | "red et" | "ret" | "reddediyorum" | "vazgeçtim" | "iptal"
        | "iptal et" | "yapma" | "no" | "cancel" => {
            return Consent::Decline;
        }
        "evet" | "evet yap" | "evet uygula" | "evet, onayliyorum" | "evet onayliyorum" | "yes"
            if pending =>
        {
            return Consent::ApprovePending;
        }
        _ => {}
    }
    if text.contains(['?', '"', '“', '”', '‘', '’', '`', '«', '»'])
        || text.split(|c: char| !c.is_alphabetic()).any(|word| {
            matches!(
                word,
                "hayir"
                    | "ama"
                    | "ancak"
                    | "eğer"
                    | "onaylamiyorum"
                    | "vermiyorum"
                    | "değil"
                    | "vazgeçtim"
                    | "yapma"
                    | "kullanma"
                    | "deme"
                    | "demek"
                    | "dersem"
                    | "dediğimde"
                    | "demiyorum"
                    | "demedim"
                    | "anlamina"
                    | "kelimesi"
                    | "ifadesi"
                    | "değiştirme"
                    | "iptal"
            )
        })
    {
        return Consent::None;
    }
    if explicit(&text) {
        return if pending {
            Consent::ApprovePending
        } else if text.contains("terminal")
            || text.contains("bu sohbet")
            || text.contains("tüm araç")
        {
            Consent::GrantChat
        } else {
            Consent::None
        };
    }

    // Voice transcription generally inserts a comma or a sentence boundary.
    // Only accept a complete approval clause at either edge of the request.
    let mut clauses = text.split(['.', ',', '!', ':', ';', '…']).map(str::trim);
    let first = clauses.next().unwrap_or_default();
    if let Some(last) = clauses.next_back()
        && (explicit(first) || explicit(last))
    {
        return Consent::Grant;
    }
    Consent::None
}
