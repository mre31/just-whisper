# Just Whisper

Rust + GTK4 ile GNOME Wayland üzerinde basılı tutarak konuşmayı metne çevirir. Whisper modellerini `whisper-rs` / `whisper.cpp`, Qwen3-ASR 1.7B modelini ayrı bir yerel Python süreciyle çalıştırır. Bu yerel modellerde ses bilgisayardan çıkmaz ve API anahtarı gerekmez. İsteğe bağlı **Gemini Transcribe Live 1** ise sesi kayıt sırasında Google’a gönderir.

Global kısayola basınca mikrofon kaydı başlar. Saatin altından kopan siyah damla genişleyerek kapsüle dönüşür. Beyaz çubuklar ses seviyelerini gösterir. Tuşu bırakınca kapsül daralır ve dönen halka görünür. Sonuç panoya konur, `ydotool` aktif alana yapıştırır. Bu yöntem Türkçe karakterleri klavye düzeninden bağımsız aktarır. Panonun mevcut içeriği sonuçla değiştirilir.

## Gereksinimler

- Rust 1.92+, C/C++ derleyici, CMake ve pkg-config.
- GTK4 4.12+ geliştirme dosyaları.
- Vulkan geliştirme dosyaları, `glslc` ve ekran kartının Vulkan sürücüsü.
- `ffmpeg`, PulseAudio/PipeWire Pulse sunucusu, `curl`, `wl-copy`, `ydotool` ve çalışan `ydotoold`.
- GNOME 48–51. Masaüstü kısayolu için `xdg-desktop-portal-gnome`; sağ AltGr için `/dev/input` okuma erişimi.
- GNOME overlay için birlikte gelen Shell eklentisi.

Fedora:

```sh
sudo dnf install gtk4-devel gcc-c++ cmake pkgconf-pkg-config vulkan-loader-devel glslc ffmpeg-free curl wl-clipboard ydotool
```

Ubuntu/Debian:

```sh
sudo apt install libgtk-4-dev build-essential cmake pkg-config libvulkan-dev glslc ffmpeg curl wl-clipboard ydotool
```

whisper-rs hazır bağlayıcı dosyaları kullandığı için libclang gerekmez. Varsayılan derleme Vulkan GPU desteği içerir. "GPU hızlandırma" açıkken model ekran kartında çalışır; uygulama hibrit makinelerde ayrık ekran kartını seçer. GPU bulunmazsa CPU kullanılır. Kullanılan aygıt model yüklenince arayüzde gösterilir. GPU ayarını değiştirmek bellekteki modeli yeniden yükler.

CUDA Toolkit gerekmez. GPU kullanmak istemiyorsanız arayüzde "GPU hızlandırma" seçeneğini kapatın. Vulkan geliştirme araçları olmayan bir makinede yalnızca CPU için `cargo build --release --no-default-features` ile derlenebilir.

## Çalıştırma

```sh
bash scripts/download-model.sh base
bash scripts/install.sh
~/.local/bin/just-whisper
```

Ayarlar sol menüde Dikte, Konuşma modeli, Ses, Performans, Uygulama ve Hakkında sayfalarına ayrılır. Arama alanı ayar adlarıyla ilgili sayfayı bulur. Sayfalar arasında geçiş, kaydedilmemiş değişiklikleri korur. Alttaki "Ayarları kaydet" düğmesi davranış, dil ve performans ayarlarını birlikte uygular. Yerel model seçimi otomatik uygulanır. Gemini için ayrıca "Etkinleştir" düğmesine basın. Kayıt durumu ve test düğmesi sol menünün altında kalır.

Arayüzde Whisper Tiny, Base, Small, Medium, Large v3, Large v3 Turbo, Qwen3-ASR 1.7B ve Gemini Transcribe Live 1 seçilebilir. İndirme ilerlemesi gösterilir; "Durdur" ile durdurulan indirme, aynı modeli tekrar seçince kaldığı yerden devam eder. Varsayılan çok dilli `base`, varsayılan dil Türkçedir. Large v3 yaklaşık 3,1 GB, Turbo yaklaşık 1,6 GB indirme gerektirir. Nicemlenmiş bir whisper.cpp GGML modelini dosya seçiciyle de açabilirsiniz. `.en` modelleri Türkçe için uygun değildir.

Model listesi açılışta kayıtlı modeli gösterir. Listeden seçtiğiniz yerel model eksikse otomatik indirilir; hazır olunca etkinleşir ve seçim kaydedilir. Model için dosya yolu seçmeye veya "Ayarları kaydet" düğmesine basmaya gerek yoktur. Kayıt/işleme sürüyorsa geçiş bittikten sonra yapılır. İndirme başarısız olur veya durdurulursa önceki model seçili ve etkin kalır; "Tekrar dene" başarısız indirmeyi sürdürür. "Etkin model" satırı kullanılan modeli gösterir. Özel GGML dosyaları listede "Özel Whisper dosyası…" seçilerek açılır; dosya seçimi otomatik uygulanır, elle girilen yolu Enter ile uygulayabilirsiniz.

İlk kurulum masaüstü girişini oluşturur; portal bu uygulama kimliğini gerektirir. Geliştirme sırasında bundan sonra `cargo run` kullanılabilir.

İlk açılışta masaüstü global kısayol izni ister. Tercih edilen kısayol `Super + Shift + Space`; portalın onayladığı gerçek kısayol arayüzde gösterilir. GNOME Ayarlar → Klavye → Kısayolları görüntüle ve özelleştir → Uygulama kısayolları bölümünden değiştirilebilir. Portal v2 destekleyen masaüstlerinde "Kısayolu değiştir" düğmesi yapılandırma penceresini açar. Portal v1 kullanan GNOME'da düğme "GNOME ayarlarını aç" olarak görünür ve klavye ayarlarını açar; mevcut kısayol çalışmaya devam eder.

"Konuşma tuşu" alanından "Sağ AltGr" seçip ayarları kaydederseniz uygulama GNOME kısayol portalı yerine Linux `evdev` olaylarını okur. Sağ AltGr tek başına basılı tutulduğunda kayıt başlar, bırakıldığında metne çevirme başlar. Sol Alt ve tuş tekrarı tetiklemez. AltGr ile başka bir tuşa basmak, örneğin `AltGr + Q`, kaydı iptal eder ve normal karakter yazımını korur. Klavye tekelleştirilmez; tuşlar diğer uygulamalara ulaşmaya devam eder. Bu yöntem [Vocalinux'un evdev yaklaşımını](https://github.com/VocaHQ/vocalinux/blob/main/src/vocalinux/ui/keyboard_backends/evdev_backend.py) kullanır; kod Rust'ta yazılmıştır.

AltGr modunda klavye olay dosyaları yalnızca okuma amacıyla açılır. Erişim eksikse arayüz bunu bildirir; uygulama otomatik olarak sistem izinlerini değiştirmez. Gerekirse:

```sh
sudo usermod -aG input "$USER"
```

Ardından oturumu kapatıp açın. `input` grubu klavye aygıtlarına genel okuma erişimi verir. Uygulama tuşlarla yazılan metni kaydetmez; yalnızca basılı tuş durumlarını konuşma tuşu için takip eder. GNOME ekran kilitliyken kayıt başlatılmaz ve mevcut kayıt/işlem iptal edilir. Kilit durumu okunamazsa AltGr devre dışı kalır. Klavye çıkarıldığında basılı tuş durumu temizlenir; yeni takılan klavyeler otomatik algılanır. Masaüstü kısayoluna geri dönmek için aynı alandan "Masaüstü kısayolu" seçip kaydedin.

## Sesli asistan ve işlem onayı

Antigravity CLI (`agy`) kurulu olmalı. İlk kullanımda terminalde `agy login` çalıştırın. Dikte → Asistan modu açıkken konuşma tuşuna kısa basın, ikinci basışta tuşu basılı tutup konuşun. Kart açıkken aynı hareketle sohbete devam edebilirsiniz. Dikte gibi asistan da 1 saniyeden kısa basılı tutmaları yok sayar; kazara yapılan basışlar soru olarak gönderilmez.

Her sohbet, ayarlardaki modelle başlar. Bu [özel ajanın](https://antigravity.google/docs/subagents/?app=cli) tek aracı `search_web`. Bilgi soruları ve “Nasıl yaparım?” soruları burada yanıtlanır. Bilgisayarınızda bir işlem istediğinizde asistan önce planı gösterir.

- **Onay vermek için** kartın altındaki “Onaylıyorum” düğmesine tıklayın veya “Onaylıyorum” deyin. “Reddet” düğmesi, “Reddet” veya “Hayır” demek bekleyen işlemi iptal eder. Başka bir soru da önceki onay isteğini geçersiz kılar.
- **İlk istekte onay vermek için** “Onaylıyorum, masaüstünde Notlar klasörü oluştur” gibi açık bir onay cümlesi kullanın. Onay ifadesi ayrı bir cümle ya da virgülle ayrılmış bir bölüm olarak algılanmazsa asistan tekrar sorabilir.
- **İzni geri almak için** imleci kartın üzerine getirip sağ üstte beliren anahtar simgesine tıklayın ya da “Yetkileri geri alıyorum” veya “Normal sohbete dön” deyin. Neon durur ve önceki konuşmanızla normal sohbete (varsayılan Helium) dönersiniz. Bir sonraki işlem için yeniden onay gerekir. Tamamlanmış değişiklikler geri alınmaz.
- **Sohbeti kapatmak için** tek kısa basın, sağ tıklayın veya × düğmesini kullanın. Yeni sohbet önceki izin ve bağlamı devralmaz.

İşlem sırasında Neon her adımı “Dosyanın içeriğini doğruluyorum.” gibi kısa bir cümleyle anlatır. Bu cümleler son yanıta ve kopyalanan metne eklenmez. Neon bir adım için açıklama göndermezse kartta işlem türü ve varsa gösterilebilen ayrıntılar görünür.

Kartın çevresinde **ince kırmızı çerçeve** görünürken aynı sohbetin sonraki işlemleri için yeniden onay sorulmaz. Her işlemde ayrı bir Orchestrator (Neon) oturumu (`gemini-pro-orchestrator-neon`) açılır. Bu oturum, terminal ve dosya erişimi dahil AGY’nin tüm varsayılan araçlarını kullanabilir. Komutlar kullanıcı hesabınızın yetkileriyle çalışır. [AGY izin kuralları](https://antigravity.google/docs/permissions/?tab=cli) geçerliliğini korur. İlk ajan, isteğinizi ve bağlamı Neon’a iletir ve sonucu sonraki sorularda kullanır. İzin yalnızca bellekte tutulur. Asistanı kapatmak, modelini veya düşünme düzeyini değiştirmek de sohbeti sonlandırır.

### Ekrana bakan sorular

Sorunuzda ekranınızdan söz ettiğinizde asistan ekranınızı görür. Örneğin “Ekranımdaki hata ne?”, “Ekrandaki tabloyu özetle”, “Şu an gördüğün sayfada ne yazıyor?” ya da “Bunu görüyor musun?” diyebilirsiniz.

Adını söylemeden bir şeyi işaret ettiğinizde de ekran görüntüsü alınır: “Bu hata ne demek?”, “Bu şarkı hangi şarkı?”, “Şu videodaki adam kim?”, “Burası neresi?”, “Bu ne?” ya da “What is this?”. Şu an ne yaptığınızı sorduğunuzda da alınır: “Hangi uygulamayı kullanıyorum?”, “Ne izliyorum?”, “Hangi sitedeyim?”. Konuşmada o şeyden daha önce söz edildiyse soru konuşmaya bağlı sayılır. Örneğin önceki cevap bir hatayı anlatıyorsa “Bu hatayı nasıl düzeltirim?” ekran görüntüsü almaz. Tek başına “bu ne?” ya da “bunu çevir” yalnızca yeni bir konuşmanın ilk sorusunda ekranı gösterir. “Ekran kartım hangisi?”, “Ekran görüntüsü nasıl alınır?” veya “Bu hafta hava nasıl?” gibi sorular ekran görüntüsü almaz.

Görüntüyü GNOME eklentisi alır. Etkin pencerenin bulunduğu monitör yakalanır; asistan kartı ve kapsül görüntüye girmez. Görüntü küçülerek karta uçar ve sorunun yanında küçük bir resim olarak kalır. Görüntü diske yazılmaz. Eklenti, görüntüyü yalnızca uygulamanın kendi oturum veri yolu adını (`io.github.justwhisper.App`) taşıyan sürece verir; başka süreçlerin isteğini reddeder.

Görüntü en fazla 2560 piksel genişliğe küçültülür ve JPEG olarak yalnızca o soruyla birlikte Helium’a gönderilir. Böylece Antigravity üzerinden Google’a ulaşır. Helium görüntüyü araç kullanmadan doğrudan model girdisi olarak görür; dosya veya terminal erişimi yoktur. Bunun için ilk ajan `agy acp` (Agent Client Protocol) ile çalışır, çünkü Antigravity’nin `stream-json` girdisi yalnızca metin kabul eder. Bir işlem ekrandaki bilgiye dayanıyorsa Helium ilgili ayrıntıları (dosya adı, hata metni gibi) Neon’a yazıyla iletir. Neon ekran görüntüsünü görmez.

Eklenti güncel değilse kartta “GNOME eklentisinin güncel sürümü gerekli” uyarısı görünür. Güncellemek için `bash scripts/reload-extension.sh` çalıştırın.

### Kartta kod, görsel ve bağlantılar

Cevaplardaki kod blokları renklendirilmiş, eş aralıklı bir kutuda görünür. Kutunun **Kopyala** düğmesi yalnızca kodu panoya kopyalar.

İki ajan da kartta görsel gösterebilir. Ajan bir görseli kendi satırında `![açıklama](adres)` olarak yazar; Helium web görselleri, Neon bilgisayardaki dosyalar için. Adres bir web sayfasıysa sayfanın önizleme görseli (`og:image`) kullanılır. Görselleri Shell değil uygulama indirir ve çözer: yalnızca herkese açık IP adreslerine bağlanılır, yönlendirmeler tek tek denetlenir, SVG ve çok büyük görseller reddedilir. Görseller vekil sunucu (proxy) ayarlarını ve `~/.curlrc` dosyasını yok sayıp doğrudan bağlanır; vekil sunucu zorunlu olan ağlarda görseller yüklenmez. Çözülen görsel en fazla 1000 piksele küçültülüp `~/.cache/just-whisper/images/` altında ham piksel olarak tutulur ve kart kapanınca silinir. Görsele tıklamak kaynağını açar.

Cevaptaki web bağlantıları, dosya ve klasör yolları tıklanabilir. Klasörler dosya yöneticisinde, dosyalar varsayılan uygulamayla açılır. Çalıştırılabilir dosyalar ve `.desktop` başlatıcıları çalıştırılmaz; yalnızca dosya yöneticisinde gösterilir. Neon, söz ettiği dosya ve klasörleri tam yol olarak yazar.

## GNOME kurulumu

```sh
bash scripts/install.sh
```

Kurulum derlenmiş uygulamayı `~/.local/bin/just-whisper`, masaüstü girişini uygulamalar dizinine ve eklentiyi `~/.local/share/gnome-shell/extensions/just-whisper@local` altına kopyalar. Eklentiyi mevcut etkin eklentileri koruyarak açar. GNOME yeni eklentiyi görmezse veya güncellemeden sonra eski sürümü kullanıyorsa oturumu kapatıp açın. Eklentiyi sonradan elle açmak için:

```sh
gnome-extensions enable just-whisper@local
```

### Eklentiyi oturumu kapatmadan yenileme

İlk kurulumdan sonra GNOME eski eklentiyi bellekte tutuyorsa oturumu bir kez kapatıp açın. Bundan sonra `gnome-extension/` içindeki `overlay.js`, `animation.js`, `card.js` veya `stylesheet.css` dosyalarını değiştirdiğinizde proje dizininde şu komutu çalıştırın.

```sh
bash scripts/reload-extension.sh
```

Komut Rust uygulamasını yeniden derlemeden göstergeyi günceller. Açık konuşma son sorudan devam eder. Yeni sürüm yüklenirken veya başlatılırken hata oluşursa önceki sürüm çalışmaya devam eder. Başarılı sürüm bir sonraki oturumda da kullanılır.

GNOME'un oturum boyunca bellekte tuttuğu yükleyiciyi (`extension.js`) veya `metadata.json` dosyasını değiştirdiğinizde `bash scripts/reload-extension.sh --install` çalıştırıp oturumu yeniden açın.

### Yapıştırma servisi

Uygulama her açılışta `systemctl --user start ydotoold.service` ile yapıştırma servisini başlatır. Sistem açılışında arka planda başlatıldığında da bu işlem yapılır. Servis zaten çalışıyorsa yeniden başlatılmaz. İşlem ayrı bir iş parçacığında yürür; arayüz açılmasını bekletmez. Başlatma hatası arayüzde gösterilir.

`ydotoold` kullanıcı servisi kurulu olmalı ve kullanıcının `/dev/uinput` erişimi bulunmalıdır. Dağıtımın ydotool servisi farklıysa kendi servis ayarını kullanın. `YDOTOOL_SOCKET` ortam değişkeni özel soket yolunu destekler. GNOME üzerinde `wtype` kullanılmaz.

Panoya kopyalandıktan sonra uygulama yapıştırmadan önce 150 ms bekler. Bu süre, `wl-copy` geçici bir pencereyle odağı aldığında odağın metin alanına dönmesine ve pano güncellemesinin ulaşmasına zaman verir. Yapıştırma tuşları 25 ms aralıklarla gönderilir.

Pencereyi kapatmak uygulamayı arka planda bırakır. Uygulama çalışırken sistem tepsisinde (`StatusNotifierItem` / AppIndicator) mikrofon simgesiyle görünür; menüden anlık durumu görebilir, ayarları açıp gizleyebilir veya uygulamadan çıkabilirsiniz. Tamamen kapatmak için menüdeki "Çıkış" seçeneğini veya "Uygulamadan çık" düğmesini kullanın. Yalnızca arka planda başlatmak için:

```sh
just-whisper --background
```

Uygulama sayfasındaki "Sistem açılışında başlat" seçeneğini açıp "Ayarları kaydet" düğmesine basın. Uygulama sonraki oturum açılışlarında pencere göstermeden arka planda başlar. Seçenek varsayılan olarak kapalıdır. Kapatıp kaydetmek otomatik başlatmayı kaldırır. Başlangıç kaydı `$XDG_CONFIG_HOME/autostart/io.github.justwhisper.App.desktop` dosyasındadır; XDG değişkeni yoksa `~/.config/autostart` kullanılır. Kayıt, ayarı kaydeden uygulamanın tam dosya yolunu kullanır. Kalıcı kullanım için kurulu uygulamadan etkinleştirin.

## Gemini Transcribe Live 1

**Konuşma modeli → Gemini Transcribe Live 1 · Bulut** seçeneğini açın. [Google AI Studio](https://aistudio.google.com/apikey) üzerinden aldığınız API anahtarını girip **Etkinleştir** düğmesine basın. Anahtar GNOME Anahtarlığı’na kaydedilir. Bunun için `secret-tool` gerekir (Fedora’da `libsecret`, Debian/Ubuntu’da `libsecret-tools`). Uygulama anahtarı ayar dosyasına yazmaz. Anahtarın model erişimi ilk bağlantıda belli olur.

Kayıtlı anahtarınız varsa alanı boş bırakabilirsiniz. Uygulamanın başlatıldığı ortamda `GEMINI_API_KEY` veya `GOOGLE_API_KEY` tanımlıysa sırasıyla bu değerler anahtarlıktan önce kullanılır. Ortam değişkeniyle çalışırken `secret-tool` gerekmez.

[Gemini Live API](https://aistudio.google.com/docs/live-api/live-transcribe) internet bağlantısı gerektirir ve kullanım ücretli olabilir. Ses kayıt sırasında 16 kHz mono PCM olarak Google’a iletilir. İptal, aktarımı ve yapıştırmayı durdurur. Önceden gönderilmiş ses geri alınamaz. Tuşu bıraktığınızda sonuç aktif alana bir kez yapıştırılır. Türkçe, İngilizce ve otomatik dil seçimi desteklenir. Yerel model indirme, GPU ve model belleği ayarları Gemini için geçerli değildir.

Gemini bağlantısı, en az 250 ms ses birikip ses seviyesi eşiği geçilince açılır. Kısa dokunuşlar (1 saniyenin altındaki basıp bırakmalar) ve dijital sessizlik işlenmeden anında kapatılır. Bağlantı erken kapanırsa mikrofon tuş bırakılana kadar kayda devam eder. Geçici bağlantı kesintisinde tuş bırakılınca uygulama bellekteki kaydın tamamını Google’a bir kez daha gönderebilir. Bu, ek kullanıma yol açabilir. İptal edilen kayıtlar ve açıkça reddedilen istekler yeniden gönderilmez.

Önceki Gemini kaydı işlenirken yeni bir kayıt başlatabilirsiniz. Mikrofon açıkken yapıştırma bekler. Yanıtlar farklı sırayla gelse bile metinler kayıt sırasıyla yapıştırılır. "İptal" etkin kaydı ve henüz yapıştırılmamış sonuçları iptal eder. Ses aktarımı bittikten sonra kesin yanıt için 12 saniye beklenir. Taslak her değiştiğinde süre yeniden başlar. Boş veya aynı taslak süreyi uzatmaz. Tuş bırakıldıktan sonraki 20 saniyelik bağlantı zaman aşımı da yeni metin geldikçe yenilenir. Kesin yanıt gelmezse son geçerli taslak kullanılır. Taslak eksik veya hatalı olabilir. Hiç metin gelmezse yapıştırma yapılmaz.

Dosya için de aynı anahtarı kullanabilirsiniz. `--backend` belirtilmezse uygulamada etkin olan model kullanılır. Dosyayı yerel işlemek için `--backend whisper` veya `--backend qwen3` seçin.

```sh
just-whisper --transcribe recording.wav --backend gemini-transcribe-live-1 --language tr
```

## Qwen3-ASR 1.7B

Konuşma modeli sayfasından **Qwen3-ASR 1.7B** seçin. İlk seçim, `uv` ile ayrı bir Python 3.12 ortamı kurar, `qwen-asr==0.0.6` ve `torch==2.10.0` paketlerini yükler, ardından resmi `Qwen/Qwen3-ASR-1.7B` modelini indirir. `uv` PATH üzerinde veya `~/.local/bin/uv` konumunda bulunmalıdır. Eksikse arayüz kurulum bağlantısını gösterir: [uv kurulumu](https://docs.astral.sh/uv/getting-started/installation/). Sistem Python paketleri değiştirilmez. Model yaklaşık 4,7 GB, çalışma ortamı da birkaç GB disk alanı kullanır.

Qwen çalışma ortamı `$XDG_DATA_HOME/just-whisper/qwen-runtime/`, model `$XDG_DATA_HOME/just-whisper/models/qwen3-asr-1.7b/` altında tutulur. Çalıştırıcı ve kurulum betiği Rust uygulamasına gömülüdür; kurulu uygulama kaynak dizinine ihtiyaç duymaz. Model sürümü sabittir, indirme tamamlanınca hazır işareti yazılır. Tuşa basmak sırasında indirme yapılmaz; tanıma yalnızca yerel dosyalarla ve çevrimdışı modda çalışır.

"GPU hızlandırma" açıkken Qwen PyTorch CUDA kullanır; CUDA aygıtı yoksa CPU'ya geçer. NVIDIA sürücüsü gerekir, ayrıca CUDA Toolkit kurmak gerekmez. Qwen Vulkan kullanmaz. CPU çalıştırma da desteklenir, ancak özellikle 1.7B modelinde daha yavaştır. Whisper'ın mevcut Vulkan desteği devam eder.

Türkçe, İngilizce ve otomatik dil seçimi desteklenir. Mikrofon, DeepFilterNet3 gürültü azaltma, iki dakikalık kayıt sınırı, overlay ve yapıştırma akışı iki model için ortaktır. Ses, 16 kHz mono PCM olarak doğrudan süreçler arasındaki borudan aktarılır; ham kayıt diske veya ağa gönderilmez. İptal, Qwen yüklemesini ve tanımayı durdurur. "Modeli tuşa basınca yükle" kapalıysa Python süreci ve model sonraki kayıtlar için bellekte tutulur; açıksa son kullanımdan sonra seçilen süre boyunca hazır tutulur ve süre dolunca kapatılır.

Modeli pencere açmadan denemek için:

```sh
just-whisper --transcribe recording.wav --backend qwen3 --language tr
```

Kurulumu arayüzden bağımsız hazırlamak için:

```sh
bash scripts/setup-qwen.sh
~/.local/share/just-whisper/qwen-runtime/bin/python scripts/qwen-worker.py download \
  ~/.local/share/just-whisper/models/qwen3-asr-1.7b
```

Çalıştırma API'si [Qwen'in resmi Transformers örneğine](https://github.com/QwenLM/Qwen3-ASR#python-package-usage) dayanır.

## Yerel model yükleme ayarı

"Modeli tuşa basınca yükle" açıkken mikrofon kayıt süreci model yüklemeden önce başlatılır. Kayıt 48 kHz mono PCM olarak bellekte birikir; seçilen model ayrı iş parçacığında yüklenir. Tuş model yüklenmeden bırakılırsa kayıt durur, gürültü azaltma ve 16 kHz dönüşümü tamamlanır, model hazır olunca ilk örnek dahil bütün kayıt modele verilir. Metin çıktıktan sonra model, "Modeli bellekte tutma süresi" kadar hazır kalır. Varsayılan süre 5 dakikadır. Yeni bir kayıt modeli tekrar kullanır ve kayıt/işleme bittikten sonra süre baştan başlar. Model kayıt veya işleme sırasında boşaltılmaz.

Performans sayfasındaki "Modeli bellekte tutma süresi" alanından Hemen boşalt, 1, 5, 10 veya 30 dakika seçebilirsiniz. GPU açıkken model VRAM, CPU ile çalışırken RAM kullanır. Süre dolunca Whisper bağlamı veya Qwen Python süreci kapatılır ve model belleği serbest bırakılır. Sonraki kayıt sırasında yeniden yüklenir. Model veya GPU aygıtı değişince eski model beklemeden boşaltılır. Ayar dosyasında `model_keep_alive_secs` saniye cinsindendir; eski ayar dosyaları da 300 saniyeyi kullanır.

"Modeli tuşa basınca yükle" kapalıyken uygulama modeli önceden yükler ve sonraki kayıtlar için sürekli bellekte tutar; süre seçimi bu modda devre dışıdır. Böylece model yükleme beklemesi ortadan kalkar, bellek kullanımı artar. Ayar değişiklikleri "Ayarları kaydet" düğmesiyle uygulanır.

Mikrofon yalnızca kayıt sırasında açılır. İki dakikalık üst sınırda kayıt otomatik durur. Mikrofon hatasında veya boş kayıtta sonuç yazılmaz. Whisper ve Qwen çeviri sırasında yeni kayıt kabul etmez. "İptal" kaydı/işlemeyi durdurur. Kısayol kaybolursa kayıt iptal edilir.

## Gürültü azaltma

"Gürültü azaltma" varsayılan olarak açıktır; eski ayar dosyaları da bu varsayılanı kullanır. DeepFilterNet3, 48 kHz kayıttaki arka plan gürültüsünü CPU üzerinde azaltır. Bu işlem Whisper ve Qwen için tuş bırakıldığında, Gemini için kayıt sırasında yapılır. Ardından ses, frekans katlanmasını önleyen yeniden örnekleme ile tanıma için 16 kHz'e dönüştürülür. Yerel modellerde işlem sırasında "Gürültü azaltılıyor…" görünür. "İptal" temizlemeyi de durdurur.

Gürültü azaltma modeli uygulama dosyasına gömülüdür; bu filtre için ek model indirme, Python veya ağ bağlantısı gerekmez. Whisper ve Qwen için ilk sesli kayıtta hazırlanır ve sonraki kayıtlar için bellekte tutulur. Gemini her canlı oturumda kendi filtresini kullanır. Her kayıt ayrı filtre durumuyla başlar. Son ses paketleri sıfırla doldurulur, filtre gecikmesi telafi edilir ve kaydın uzunluğu korunur. Sessizlik ve çok kısa tuş basmaları filtreyi yüklemez. Temizleme sonrası enerji kontrolü, yeterince bastırılmış gürültünün Whisper'a gitmesini engeller; bu kontrol tam bir konuşma algılayıcısı değildir.

Kafe, fan ve benzeri arka plan seslerini azaltmak için kullanılabilir. Yakındaki kişilerin konuşmalarını tamamen ayırma garantisi yoktur. Mikrofonu ağza yakın tutmak yardımcı olur. Sessiz ortamda sesiniz bozulursa seçeneği kapatıp "Ayarları kaydet" düğmesine basın. Bu, filtre modelini bellekten çıkarır. Filtre hatası arayüzde gösterilir; aynı seçenekle temizlemeden devam edebilirsiniz.

Uygulama [DeepFilterNet'in yerel Rust/Tract uygulamasını](https://github.com/Rikorose/DeepFilterNet/tree/d375b2d8309e0935d165700c91da9de862a99c31/libDF) ve bu sürümün DeepFilterNet3 modelini kullanır. Kaynak sürümü ve uyumlu Tract bağımlılıkları sabittir; yeniden derleme aynı API ve modeli kullanır. Tract 0.21.4'ün geliştirme derlemesindeki grafik adı kontrolü gömülü modelin ürettiği yinelenen bias adlarını reddettiği için yalnızca `tract-core` bağımlılığının debug kontrolleri kapalıdır. Uygulamanın debug kontrolleri açıktır. MIT lisans bildirimi kurulumla `just-whisper/licenses/` dizinine kopyalanır.

## Tuş basılıyken sistem sesi

Ayarlar > Ses bölümündeki slider, konuşma tuşu basılıyken sistem çıkış sesini mevcut düzeyin seçilen oranına indirir. %100 ses düzeyini değiştirmez, %0 sesi kapatır. Tuş bırakılınca veya kayıt iptal edilince önceki ses düzeyi ve sessiz durumu geri yüklenir. PipeWire için `wpctl`, yoksa PulseAudio uyumlu `pactl` kullanılır.

## Konuşurken diğer uygulamaları susturma

Ayarlar > Ses bölümündeki **Konuşurken diğer uygulamaları sustur** anahtarı varsayılan olarak açıktır. Dikte ya da asistan için tuş basılıyken Just Whisper, PipeWire’da algıladığı diğer mikrofon kayıtlarını sessize almayı dener. Konuşmadan önce “Mikrofon koruması hazır” göstergesini bekleyin. Uyarı görünürse diğer uygulamalar sizi duyabilir. Hazır durumu sadece son taramada algılanan akışlar içindir; bu özellik kesin bir gizlilik sınırı değildir. Kayıt bittiğinde geri açma hemen başlar. Mikrofonun kendisi kapanmaz.

- Yalnızca algılanan mikrofon kaynaklarına bağlı kayıtlar sessize alınır. Çift yönlü ses aygıtlarında fiziksel kayıt çıkışı veya açıkça monitör olmayan çıkış kullanılır; masaüstü sesini kaydeden izleme akışları kapsam dışıdır.
- İlk 160 ms içinde bırakılan asistan dokunuşları ve bu sürede iptal edilen AltGr tuş birleşimleri mikrofon korumasını başlatmaz. Kayıt göstergesi açıldığında koruma hazırlanır.
- EasyEffects ve loopback gibi kendi ses aygıtını oluşturan araçlar susturulmaz. Bu araçların mikrofonu işleyip başka uygulamalara aktardığı sanal mikrofonu dinleyen uygulamalar ise susturulur.
- Konuşma sırasında yeni açılan akışlar sonraki taramada fark edilir. Taramalar arasındaki bekleme yaklaşık çeyrek saniyedir; PipeWire komutları gecikirse daha uzun sürebilir.
- Sizin elle sessize aldığınız kayıtlar olduğu gibi kalır.
- Geri açma geçici olarak başarısız olursa arayüz uyarır ve tekrar denenir. Uygulama kayıt sırasında çökerse, geri açmayı bekleyen akışlar `$XDG_RUNTIME_DIR` içindeki kurtarma listesinden sonraki açılışta yeniden denenir.

Bu özellik `pw-dump` ve `wpctl` kullanır. Kayıtların sessize alınıp geri açıldığını, gerçek mikrofon yerine sanal PipeWire aygıtlarıyla sınamak için:

```sh
cargo test real_listener_is_muted_and_restored -- --ignored --nocapture
```

## Overlay

GNOME, GTK layer-shell protokolünü desteklemediği için Shell eklentisi göstergeyi çizer. GTK4 uygulaması oturum D-Bus hattında `io.github.justwhisper.App` adından `/io/github/justwhisper/App` yolundaki `io.github.justwhisper.Overlay.Update(sad)` sinyalini gönderir. Durum `hidden`, `recording` veya `processing`; dizi gerçek sesin FFT bantlarıdır. Gösterge birincil monitörde GNOME saatinin hemen altında açılır. Klavye odağını almaz ve tıklamaları engellemez.

Gemini taslağı geldiğinde siyah kapsül aşağı doğru genişler. Ses çubuklarının altındaki kelimeler sağdan sola kayar. Ortadaki kelime beyazdır, iki yanındaki kelimeler kenarlara doğru silikleşir. En az iki kelime geldiğinde en yeni kelime sağda kalır ve sonraki kelime geldiğinde merkeze kayar. Tuşu bıraktığınızda da sonuç beklenirken bu düzen korunur. Gösterge açıkken uygulama sadece son yedi kelimeyi göstergeye özel D-Bus sinyaliyle iletir. Bu kelimeler tanı günlüğüne yazılmaz.

Kapsül tam siyah, kenarlıksız ve gölgesizdir. İşlem bittiğinde gösterge yukarı çıkar, panelin alt kenarına değince yassılaşır ve iki yana dalgalar yayılır. Uygulama kapanırsa veya üç saniye sinyal gelmezse aynı hareketle gizlenir. Gizliyken animasyon durur. **Uygulama → Konuşma göstergesi** ayarıyla açıp kapatabilirsiniz.

Bu sürüm GNOME Wayland içindir. Diğer Wayland masaüstlerinde portal desteğine bağlı olarak kısayol ve ydotool çalışabilir; overlay için o masaüstüne uygun bir uygulama gerekir.

## Dosyalar ve doğrulama

Ayarlar `$XDG_CONFIG_HOME/just-whisper/config.json`, modeller `$XDG_DATA_HOME/just-whisper/models/` altında tutulur. XDG değişkenleri yoksa `~/.config` ve `~/.local/share` kullanılır. Ham kayıt diske kaydedilmez.

Masaüstü uygulamasının tanı günlüğü `$XDG_STATE_HOME/just-whisper/just-whisper.log` dosyasındadır. Varsayılan yol `~/.local/state/just-whisper/just-whisper.log` şeklindedir. Dosya yalnızca kullanıcı tarafından okunabilir ve 1 MiB dolduğunda bir önceki günlük `.log.1` olarak saklanır. Zaman damgası, süreç ve kayıt numarası, AltGr durumu, mikrofon süreleri, bağlantı aşamaları, hata kodları ve yapıştırma süreleri kaydedilir. Ses, konuşma metni, pano içeriği, diğer tuşların kimlikleri ve API anahtarı kaydedilmez.

```sh
tail -n 100 "${XDG_STATE_HOME:-$HOME/.local/state}/just-whisper/just-whisper.log"
```

Bir dakika bekledikten sonra art arda iki kaydı, gerçek mikrofonu ve Gemini hizmetini kullanmadan FFmpeg ile sınamak için `cargo test live_after_idle_reopens_ffmpeg_on_immediate_repress -- --ignored --nocapture` çalıştırın.

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

GJS ve GTK 3 kuruluysa göstergeyi mikrofona veya masaüstü oturumuna ihtiyaç duymadan sınayabilirsiniz. Test, açılışı, kapsülün rengini, daralmayı, kelime geçişlerini, dönüş dalgalarını ve panel sınırını denetler.

```sh
gjs -m scripts/test-overlay.js
gjs -m scripts/test-markdown.js
# XWayland oturumunda yüksek ölçekli kapsülü de denetlemek için
GDK_SCALE=2 gjs -m scripts/test-overlay.js --hidpi
```

GNOME Shell kuruluysa aşağıdaki testler ayrı bir D-Bus oturumunda sanal ekran açarak takip sorularında kaydırmayı, karttaki görselleri ve bağlantıları, sürüm değişimini ve hatalı yüklemelerden sonra eski sürümün korunmasını denetler.

```sh
bash scripts/test-card-scroll.sh
bash scripts/test-card-media.sh
bash scripts/test-extension-reload.sh
bash scripts/test-screen-capture.sh
```

GTK oturumunda sayfa geçişlerini, Türkçe aramayı, model seçimini ve küçük pencerede indirme kontrollerini doğrulamak için:

```sh
cargo test ui::tests::settings_navigation_search_and_model_selection -- --ignored --test-threads=1
```

Kurulu Qwen modeliyle bellek süresini doğrulamak için referans `jfk.wav` dosyasını kullanın:

```sh
QWEN_TEST_AUDIO=/tmp/just-whisper-jfk.wav cargo test qwen_reuses_model_during_recording_and_reloads_after_idle_expiry -- --ignored --test-threads=1
```

Bu test bir saniyelik bekleme süresiyle art arda iki kaydın tek model yüklemesini kullanmasını, kayıt sürerken modelin boşaltılmamasını ve süre dolduktan sonra sonraki kaydın modeli yeniden yüklemesini doğrular. Mikrofon açmaz veya metin yapıştırmaz.

Gerçek model ve model yüklenmeden tuş bırakma testi için whisper.cpp'nin `samples/jfk.wav` referansını indirin:

```sh
curl -fL https://raw.githubusercontent.com/ggml-org/whisper.cpp/master/samples/jfk.wav -o /tmp/just-whisper-jfk.wav
WHISPER_TEST_MODEL="$HOME/.local/share/just-whisper/models/ggml-base.bin" \
WHISPER_TEST_AUDIO=/tmp/just-whisper-jfk.wav cargo test engine::tests:: -- --ignored --test-threads=1
```

Bu testler temiz referans konuşmayı, aynı konuşmaya eklenmiş pembe gürültüyü ve model hazır olmadan tuş bırakma senaryosunu DeepFilterNet3 açıkken doğrular. Son test mikrofon yerine referans dosyasını gerçek zamanlı okur, modelin hazır olmasını özellikle bekletir, tuş bırakıldıktan sonra modeli açar ve başlangıç kelimelerinin çıktıda kaldığını kontrol eder. Gerçek mikrofon veya aktif alana yazma testine gerek kalmadan kayıt/model eşzamanlılığı doğrulanır. Standart testler ayrıca gerçek DFN3 modeliyle gürültü enerjisinin düşmesini ve art arda kayıtların birbirini etkilememesini kontrol eder.

Gerçek kernel giriş olaylarını doğrulamak için çalışan `ydotoold` ve klavye okuma erişimiyle aşağıdaki testi çalıştırabilirsiniz. Sanal klavyeden bir AltGr basma/bırakma olayı üretir; ses kaydetmez veya metin yazmaz:

```sh
cargo test kernel_events_preserve_right_alt_press_and_release -- --ignored
```

Gerçek Wayland oturumunda odaklı GTK alanına 20 ardışık Türkçe ve Unicode yapıştırmayı doğrulamak için aşağıdaki testi çalıştırabilirsiniz. Test ayrı bir pencere açar, panoyu değiştirir ve bitince temizler:

```sh
cargo test repeatedly_pastes_unicode_into_focused_entry -- --ignored
```

Ses dosyasını pencere açmadan çevirmek için:

```sh
just-whisper --transcribe recording.wav --backend whisper --language tr --model /path/to/ggml-large-v3.bin
```

Dosyadan metne çevirme de kayıtlarla aynı gürültü azaltma ayarını kullanır. Karşılaştırmak için yalnızca o komutta kapatabilirsiniz:

```sh
just-whisper --transcribe recording.wav --language tr --no-noise-reduction
```

Elle uçtan uca kontrol: bir metin alanına odaklanın, global kısayolu basılı tutup Türkçe konuşun, bırakın. Başlangıç kelimelerinin korunmasını, pill'in yuvarlağa dönüşmesini ve metnin aktif alana yapışmasını kontrol edin. Aynı testi model yükleme ayarı açık ve kapalıyken tekrarlayın. Terminalde `Ctrl + Shift + V` seçin. ydotoold durdurulursa sonuç panoda kalır ve arayüz hatayı gösterir.

Kaynaklar: [Whisper modelleri ve GGML dönüştürme](https://github.com/ggml-org/whisper.cpp/tree/master/models), [GlobalShortcuts portalı](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.GlobalShortcuts.html), [ydotool](https://github.com/ReimuNotMoe/ydotool), [GNOME layer-shell desteği](https://github.com/wmww/gtk4-layer-shell#supported-desktops).
