use anyhow::{Context, Result};
use gtk::{gio, glib};

const BUS: &str = "io.github.justwhisper.Overlay";
const PATH: &str = "/io/github/justwhisper/Screen";
const IFACE: &str = "io.github.justwhisper.Screen";
// The Shell composites and encodes a full monitor before it replies.
const TIMEOUT_MS: i32 = 10_000;

/// A screenshot of the monitor the user is working on, as sent to the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shot {
    pub mime: String,
    pub data: Vec<u8>,
}

fn normalized(text: &str) -> String {
    text.replace('İ', "i")
        .to_lowercase()
        .replace('ı', "i")
        .replace(['’', '\''], " ")
}

/// Things people point at on screen without naming them: "bu hata",
/// "şu şarkı", "this error". Stems, so suffixed forms ("hatayı") match too.
const POINTED: &[&str] = &[
    "hata",
    "uyari",
    "şarki",
    "kod",
    "komut",
    "çikti",
    "log",
    "terminal",
    "sayfa",
    "site",
    "makale",
    "haber",
    "video",
    "film",
    "dizi",
    "resim",
    "resm",
    "görsel",
    "fotoğraf",
    "foto",
    "grafik",
    "tablo",
    "şema",
    "diyagram",
    "harita",
    "yazi",
    "metin",
    "metn",
    "kelime",
    "cümle",
    "paragraf",
    "mesaj",
    "mail",
    "posta",
    "bildirim",
    "yorum",
    "tweet",
    "soru",
    "denklem",
    "formül",
    "pencere",
    "uygulama",
    "program",
    "menü",
    "buton",
    "düğme",
    "ikon",
    "simge",
    "link",
    "bağlanti",
    "dosya",
    "klasör",
    "oyun",
    "ürün",
    "logo",
    "font",
    "renk",
    "kişi",
    "adam",
    "kadin",
    "oyuncu",
    "şarkici",
    "yer",
    "hayvan",
    "bitki",
    "kedi",
    "köpek",
    "error",
    "song",
    "page",
    "code",
    "video",
    "image",
    "picture",
    "photo",
    "chart",
    "table",
    "message",
    "warning",
    "window",
    "website",
    "word",
    "sentence",
];

/// Verb stems for "what am I doing on the computer": kullanıyorum, izliyorum…
const ACTIVITIES: &[&str] = &[
    "kullan", "izl", "dinl", "ok", "bak", "oyn", "yap", "çaliş", "yaz", "düzenl", "gez", "ar",
];

fn split_words(text: &str) -> Vec<String> {
    normalized(text)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn pointed(word: &str) -> Option<&'static str> {
    POINTED.iter().copied().find(|stem| word.starts_with(stem))
}

/// Whether the question needs a screenshot. Explicit references ("ekranımda",
/// "şu an gördüğün") always do. A question that points at something it never
/// names ("bu hata ne", "bu şarkı hangisi") does too, unless the conversation
/// already talked about that thing. "Ekran kartı" or "bu hafta" do not.
pub fn wants_screen(text: &str, earlier: &[&str]) -> bool {
    let words = split_words(text);
    let word = |test: &dyn Fn(&str) -> bool| words.iter().any(|w| test(w));
    let pair = |first: &[&str], second: &dyn Fn(&str) -> bool| {
        words
            .windows(2)
            .any(|w| first.contains(&w[0].as_str()) && second(&w[1]))
    };
    let explicit = word(&|w| {
        w.starts_with("ekranim")
            || w.starts_with("ekrandaki")
            || w == "ekranda"
            || w.starts_with("gördüğün")
            || w == "görüyorsun"
    }) || pair(&["ekrana"], &|w| {
        ["bak", "bakar", "bakabilir", "baksana"].contains(&w)
    }) || pair(&["ekrani"], &|w| {
        ["oku", "okur", "incele", "açikla"].contains(&w)
    }) || pair(&["görüyor", "görebiliyor"], &|w| {
        ["musun", "misin"].contains(&w)
    }) || pair(&["my"], &|w| ["screen", "display"].contains(&w))
        || pair(&["on"], &|w| w == "screen")
        || (pair(&["you"], &|w| ["see", "seeing"].contains(&w)) && !pair(&["as"], &|w| w == "you"));
    if explicit {
        return true;
    }

    // Questions about what the user is doing right now: "Şu an hangi uygulamayı
    // kullanıyorum?", "Ne izliyorum?", "Burası neresi?", "What am I watching?"
    let asks = word(&|w| {
        [
            "ne", "neye", "neyi", "nereye", "hangi", "hangisi", "kim", "kimi", "neresi", "nerede",
        ]
        .contains(&w)
    });
    let doing = word(&|w| {
        ACTIVITIES.iter().any(|verb| {
            ["iyorum", "uyorum", "üyorum"]
                .iter()
                .any(|ending| w.strip_suffix(ending).is_some_and(|stem| stem == *verb))
        })
    });
    let inside = pair(&["hangi"], &|w| {
        ["dayim", "deyim", "tayim", "teyim"]
            .iter()
            .any(|ending| w.ends_with(ending))
    });
    let english = pair(&["am"], &|w| w == "i")
        && word(&|w| {
            [
                "looking",
                "watching",
                "listening",
                "using",
                "reading",
                "playing",
                "seeing",
            ]
            .contains(&w)
        });
    if (asks && doing) || inside || english || word(&|w| ["burasi", "şurasi"].contains(&w)) {
        return true;
    }

    // "Bu hatayı" points at the screen only if no earlier turn named an error.
    let said: Vec<String> = earlier.iter().flat_map(|text| split_words(text)).collect();
    let unnamed =
        |w: &str| pointed(w).is_some_and(|stem| !said.iter().any(|said| said.starts_with(stem)));
    if pair(
        &["bu", "şu", "buradaki", "şuradaki", "şurdaki", "this"],
        &unnamed,
    ) {
        return true;
    }

    // A bare "bu ne?" or "bunu çevir" can only mean the screen when there is
    // nothing earlier for it to refer to.
    if !earlier.is_empty() {
        return false;
    }
    let english = (pair(&["what", "who", "where"], &|w| w == "is" || w == "s"))
        && words.iter().any(|w| w == "this");
    english
        || word(&|w| {
            [
                "bunu",
                "bunun",
                "bunda",
                "bundaki",
                "şunu",
                "şunun",
                "şunda",
                "şundaki",
                "buradaki",
                "şuradaki",
                "şurdaki",
                "şurada",
                "şurda",
            ]
            .contains(&w)
        })
        || pair(&["bu", "şu"], &|w| {
            [
                "ne", "nedir", "neymiş", "kim", "kimdir", "neresi", "nerede", "hangi", "hangisi",
            ]
            .contains(&w)
        })
}

/// Ask the Just Whisper Shell extension for a screenshot. The extension
/// serves only the owner of this app's bus name, and it animates every
/// capture into the card, so a capture is never invisible to the user.
pub fn capture(turn: u64) -> Result<Shot> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .context("Oturum veri yoluna bağlanılamadı")?;
    let reply = bus
        .call_sync(
            Some(BUS),
            PATH,
            IFACE,
            "Capture",
            Some(&(turn,).into()),
            Some(glib::VariantTy::new("(ays)").unwrap()),
            gio::DBusCallFlags::NONE,
            TIMEOUT_MS,
            gio::Cancellable::NONE,
        )
        .map_err(|error| {
            let missing = matches!(
                error.kind::<gio::DBusError>(),
                Some(
                    gio::DBusError::ServiceUnknown
                        | gio::DBusError::UnknownMethod
                        | gio::DBusError::UnknownObject
                        | gio::DBusError::UnknownInterface
                )
            );
            if missing {
                anyhow::anyhow!(
                    "Ekran görüntüsü için GNOME eklentisinin güncel sürümü gerekli. \
                     'bash scripts/reload-extension.sh' çalıştırın."
                )
            } else {
                anyhow::anyhow!("Ekran görüntüsü alınamadı: {}", error.message())
            }
        })?;
    let (data, mime) = reply
        .get::<(Vec<u8>, String)>()
        .context("Ekran görüntüsü okunamadı")?;
    anyhow::ensure!(
        !data.is_empty() && mime.starts_with("image/"),
        "Ekran görüntüsü boş geldi"
    );
    Ok(Shot { mime, data })
}

#[cfg(test)]
mod tests {
    use super::wants_screen;

    #[test]
    fn explicit_screen_references_capture() {
        for text in [
            "Ekranımda ne görüyorsun?",
            "Ekranımdaki hatayı açıkla",
            "EKRANDAKİ tabloyu özetle",
            "Şu an gördüğün sayfada ne yazıyor?",
            "Ekrana bakar mısın, bu ne?",
            "Bunu görüyor musun?",
            "Ekranı oku",
            "What's on my screen?",
            "Can you see this error?",
        ] {
            assert!(wants_screen(text, &[]), "{text}");
            assert!(
                wants_screen(text, &["Ekranındaki hata bir yazım hatası."]),
                "{text}"
            );
        }
    }

    #[test]
    fn pointing_at_something_unnamed_captures() {
        for text in [
            "Bu hata ne demek?",
            "Bu hatayı nasıl düzeltirim",
            "Bu şarkı hangi şarkı?",
            "Şu videodaki adam kim?",
            "Buradaki kodu açıkla",
            "Bu ne?",
            "Bunu Türkçeye çevir",
            "What is this?",
            "Why does this error happen?",
            "Şu an hangi uygulamayı kullanıyorum?",
            "Burası neresi?",
            "Ne izliyorum?",
            "Ne okuyorum?",
            "Hangi dosyayı düzenliyorum?",
            "Neye bakıyorum şu an?",
            "Hangi sitedeyim?",
            "What am I looking at?",
        ] {
            assert!(wants_screen(text, &[]), "{text}");
        }
        // A follow-up about something already discussed refers to the chat.
        let earlier = [
            "Terminalde neden hata alıyorum?",
            "Bu hata izinlerden kaynaklanıyor.",
        ];
        for text in [
            "Bu hatayı nasıl düzeltirim?",
            "Bu ne demek?",
            "Bunu açar mısın?",
        ] {
            assert!(!wants_screen(text, &earlier), "{text}");
        }
        assert!(wants_screen("Peki bu şarkı ne?", &earlier));
        assert!(wants_screen("Şimdi ne dinliyorum?", &earlier));
    }

    #[test]
    fn ordinary_questions_do_not_capture() {
        for text in [
            "Ekran kartım hangisi?",
            "Ekran görüntüsü nasıl alınır?",
            "Ekran parlaklığını nasıl düşürürüm?",
            "Dolar kaç TL?",
            "Seni görmek isterdim",
            "As you see fit, rename it",
            "Bu hafta hava nasıl olacak?",
            "Bu yılın en iyi şarkıları hangileri?",
            "En iyi film bu mu?",
            "Bu arada saat kaç?",
            "Python'da hata yakalama nasıl yapılır?",
            "This week in tech",
            "Hangi kitabı okumalıyım?",
            "Ne yapmalıyım?",
            "Bugün hava nasıl olacak?",
            "Kullanıcı adımı unuttum",
        ] {
            assert!(!wants_screen(text, &[]), "{text}");
        }
    }
}
