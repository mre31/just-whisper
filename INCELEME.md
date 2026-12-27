# Just Whisper: kod incelemesi

**Dal:** `mute-other-apps-while-recording` · **HEAD:** `9900207` (#4)  
**Kapsam:** Fedora’daki yerel çalışma ağacı. Satır numaraları, Git’e henüz işlenmemiş değişiklikler dahil, inceleme anındaki dosyalara aittir.

**Karar:** Yeni mikrofon korumasını varsayılan açık olarak yayımlamadan önce ilk iki bulguyu çözmek gerekir. En önemli risk, kullanıcı tuşu bıraktığında kaydın durmaması. İkinci risk, toplantı uygulamasının susturulamadığının kullanıcıya gösterilmemesi.

Bu bir **statik kod incelemesi**. Uygulamayı, testleri ve mikrofonu çalıştırmadım. Aşağıdaki bulgular kodun izin verdiği durumları anlatır; gerçek bir görüşmede kayıt veya ses sızıntısı gözlemlenmiş değildir.

## Mimari ve kapsam

Rust/GTK4 uygulamasında portal veya AltGr olayları motorun komut kuyruğuna giriyor. FFmpeg sesi alıyor. Dikte yerelde Whisper veya Qwen3 ile, isteğe bağlı olarak da Gemini Live ile işleniyor. Dikte sonucu panodan etkin alana yapıştırılıyor. Çift basışta açılan asistanın ayrı bir AGY oturumu ve araç onayı var. Dolayısıyla yerel ses tanıma, asistan sorularının da yerel kaldığı anlamına gelmiyor.

Öncelik kayıt yaşam döngüsü, yeni PipeWire koruması ve asistanın izin göstergesiydi. `src/mic_guard.rs` dosyasının hem hazırlama alanındaki hem sonraki değişiklikleri dahil, diskteki son hali incelendi. `tools/wakeword/listen.py` ayrı bir deneme betiği; ana uygulamanın sürekli dinlediğine kanıt değil.

## 1. Yüksek · Hızlı çift basışta ikinci kaydın bırakma olayı kaybolabilir

**Kanıt:** `src/engine.rs:101–139, 1049–1067, 1233–1269`; `src/audio.rs:13–15, 165–170`. **Güven:** Yüksek, belirli bir zamanlamaya bağlı. Bu risk mevcut yerel motorda da var; yeni PipeWire özelliğine özgü değil.

Asistan açıkken kısa ilk basışın bırakılması, motor ilk `Stop` komutunu işlemeden durumu `IDLE` yapıyor. İkinci basış bu arada kabul edilip durumu `RECORDING` yapabiliyor. Ardından ilk kayda ait `Stop`, bu yeni durumu tekrar `IDLE` ile değiştiriyor. Kuyruktaki ikinci `Start`, yalnızca Gemini’de `RECORDING` durumunu geri yazıyor. Whisper ve Qwen’de ikinci bırakma, beklediği durumu bulamayınca `Stop` göndermiyor.

**Etki:** Kullanıcı tuşu bıraktığı halde mikrofon açık kalabilir. Normal ses akışında 120 saniyelik ses sınırına kadar kayıt birikebilir. Bu, duvar saatiyle kesin bir kapanma süresi değil.

**Düzeltme:** Her kabul edilen basışa bir kayıt kimliği verin; bırakma komutunu bu kimlikle kuyruğa alın. Eski kaydın bitişi yeni kaydın durumunu değiştirmesin. Durum geçişlerini mümkünse tek yerde, motor döngüsünde yönetin.

**Doğrulama:** Sahte kayıt kaynağıyla ilk `Stop` işlenmeden ikinci basışı kuyruğa alın. İkinci kayıt başladıktan sonra tuşu bırakın; kaydın sınırı beklemeden kapandığını Whisper ve Qwen için ayrı ayrı doğrulayın. Mevcut çift basış testi Gemini kullanıyor (`src/engine.rs:2235–2267`).

## 2. Yüksek · Toplantı susturulamazsa uyarı görünmeyebilir

**Kanıt:** `src/config.rs:60`; `src/engine.rs:796–802, 1080–1093, 1127`; `src/mic_guard.rs:178–188, 265–283`; `src/ui.rs:597–603, 1435–1462, 1513–1518`. **Güven:** Yüksek.

Kayıt başladıktan sonra başka bir iş parçacığı PipeWire akışlarını bulup tek tek susturuyor. Motor başarı yanıtı beklemiyor. Bir akışta `set_mute` hata verirse o tarama erken bitiyor. Hata sıradan bir `Event::Status` olarak iletiliyor; arayüz kayıt sırasında bu olayları yok sayıyor. Buna karşılık ayar metni, diğer uygulamaların sesi duymayacağını kesin bir ifadeyle söylüyor.

**Etki:** Koruma henüz hazır değilken ilk kelimeler, hata sürerse daha fazlası toplantıya gidebilir. Kullanıcı normal kayıt göstergesini görmeye devam edebilir.

**Düzeltme:** Koruma durumunu kayıt durumundan ayırın. İlk tarama sonucu gelene kadar “Koruma hazırlanıyor”, başarısızlıkta “Diğer uygulamalar sizi duyabilir” uyarısını kayıt üzerinde gösterin. Tek bir akış hatasında kalanları atlamayın. Kesin gizlilik vaat etmek yerine kapsamı ve gecikmeyi açıkça belirtin.

**Doğrulama:** Sahte PipeWire yanıtlarını geciktirin ve iki dinleyiciden ilkinde hata döndürün. Uyarının kayıt boyunca göründüğünü ve ikinci dinleyicinin yine de işlendiğini doğrulayın.

## 3. Orta · Tuş bırakıldıktan sonra toplantının sesi geç açılabilir

**Kanıt:** `src/engine.rs:796–802, 1208–1236, 1305–1333, 1344–1407`. **Güven:** Yüksek.

Diğer uygulamaların mikrofonunu geri açma komutu motorun bir sonraki turunda gönderiliyor. Yerel yolda kayıt alınmış olsa bile motor önce gürültü azaltmayı, gerekirse model yüklemeyi, metne dönüştürmeyi ve dikte için yapıştırmayı bekliyor. Gemini yolu ise işi ayrı iş parçacığına bırakıyor.

**Etki:** Kullanıcı tuşu bıraktıktan hemen sonra toplantıya dönerse özellikle soğuk model yüklemesinde ilk cümlesi duyulmayabilir.

**Düzeltme:** Korumanın bitiş komutunu kaydın durdurulduğu noktada, yerel işlem başlamadan gönderin. İptal, otomatik bitiş ve kapanışta aynı temizleme yolunu kullanın.

**Doğrulama:** Yerel model yükleyicisini sahte bir bekleme noktasıyla duraklatın. Model hazır olmadan önce koruma işçisinin geri açma komutunu aldığını doğrulayın.

## 4. Orta · Başarısız geri açma kaydı sonraki oturumda kaybolabilir

**Kanıt:** `src/mic_guard.rs:162–169, 178–188, 192–213, 237–257`. **Güven:** Yüksek, geçici PipeWire hatası ve ardından yeni kayıt gerektiriyor.

Geri açma başarısız olursa kalan akışlar kurtarma dosyasına yazılıyor, fakat bellekteki liste boşaltılıyor. Kurtarma yalnızca uygulama açılışında deneniyor. Bu arada yeni bir kayıt başka bir uygulamayı susturursa aynı dosyaya yalnızca yeni liste yazılıyor. Önceki akış hâlâ sessiz olduğu için yeni tarama onu da atlıyor.

**Etki:** Önceki toplantı uygulaması sessiz kalabilir; yeniden başlatmak dahi artık o kaydı geri getirmeyebilir.

**Düzeltme:** Bekleyen geri açmaları etkin kayıttan ayrı tutun. Kurtarma listesini akış kimliği ve seri numarasına göre birleştirip atomik güncelleyin. Başarılı geri açma veya doğrulanmış akış kapanışı dışında girdiyi silmeyin.

**Doğrulama:** A akışının geri açılması bir kez hata versin. Sonraki kayıtta B susturulup başarıyla geri açılsın. A tekrar denenene kadar kurtarma kaydında kalmalı.

## 5. Orta · Takip sorusu yarıda kesilirse asistan kartı gerçek izin durumunu yansıtmayabilir

**Kanıt:** `src/engine.rs:667–684, 979–987, 1094–1103, 1257–1265`; `src/assistant.rs:211–225, 749–754, 776–782`; `gnome-extension/card.js:639–641`. **Güven:** Orta, zamanlamaya bağlı.

Takip sorusu dinlenmeye başlandığında önceki yanıtın kimliği sıfırlanıyor ve kayıt sırasında gelen bütün asistan güncellemeleri atılıyor. Buna araç erişimini bildiren `ToolAccess` de dahil. Önceki işçinin durması ise yeni soru gerçekten gönderildiğinde gerçekleşiyor. Arada daha önce onaylanmış bir işlem için erişim durumu değişir ve kısa takip kaydı iptal edilirse kart eski değerine dönebiliyor.

**Etki:** İşçinin bildiği sohbet izni ile karttaki kırmızı çerçeve ve geri alma düğmesi farklı olabilir. Bu, tek başına izinsiz işlem yapıldığı anlamına gelmez.

**Düzeltme:** İzin durumunu metin akışından ayrı, sohbet kimliğine bağlı tutun. Kısa takip, iptal ve hata dönüşlerinde kartı işçinin güncel izin durumuyla eşitleyin.

**Doğrulama:** Önceki isteğin izin güncellemesini takip kaydı sırasında iletin, ardından takip kaydını kısa kesip kartın izin ve geri alma durumunu kontrol edin.

## Öncelikli test yatırımı

Mevcut testlerde `mic_guard::worker`, `cfg!(test)` altında komutları tüketip etkisiz bırakıyor (`src/mic_guard.rs:248–254`). Sanal mikrofon testi ise susturma ve geri açmayı doğrudan çağırıyor (`src/mic_guard.rs:444–466`). İlk adım olarak motora komutların sırasını kaydeden bir sahte koruma işçisi eklemek, gerçek mikrofonu açmadan ilk üç bulgunun regresyon testlerini yazmayı kolaylaştırır.
