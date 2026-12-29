# AxTBoT — Rust Discord Botu

Seviye, moderasyon, bilet, müzik, ekonomi ve topluluk özelliklerini tek, hafif bir Rust botunda toplar.
`serenity` + `poise`, `tokio`, `sqlx` (PostgreSQL), `redis`. Hafif: Windows'ta ~35 MB RAM.

## Özellikler

| Modül | Komutlar | Not |
|---|---|---|
| Genel | `/ping` | Gateway, REST, PostgreSQL ve Redis gecikmeleri |
| Web paneli | `/panel` | Tek kullanımlık giriş bağlantısı → tarayıcıda panel: bot durumu, canlı loglar, yeniden başlatma (sahip); sunucu yöneticileri için eklenti kartları ve ayar formları (hoş geldin/veda (resimli kart, özelden karşılama, ek roller), doğrulama, seviye, moderasyon, koruma, olay kayıtları (olay olay seçilebilir), starboard, öneriler, doğum günü, biletler, sosyal akışlar, yapay zekâ, bot profili, hayvan yakalama, ek starboard'lar, müzik, ModMail, yıkım koruması, etiketler, ekonomi / mağaza, sayaç kanalları, geçici odalar, anket, çekiliş, başvuru formları, davet takibi, otomatik cevaplar, yayın ve video duyuruları, topluluk araçları, panel ayarları / bot yöneticisi rolleri), rol menüsü ve otomasyon için hazır şablonlar, eklenti arama kutusu, sıralama ve istatistik sayfaları (14 günlük mesaj grafiği, en hareketli kanallar, üye giriş / çıkış grafiği, 7 günlük kalıcılık oranı, en aktif saatlerin ısı haritası). **Arayüz:** tek kenar çubuğu (sunucu seçici, arama, katlanır alan grupları; dar ekranda soldan çekmece), alan sekmeleriyle süzülen modül kartları, katlanır (akordeon) ayar bölümleri; varsayılan **gece** teması, eski Lacivert tema ve Deniz yosunu vurgu rengi Görünüm sayfasında seçilebilir. Kurulum sihirbazı (`/panel/sunucu/{id}/kurulum`): izinler ve temel özellikler adım adım. Mesaj yazılan her alanın yanında **canlı Discord önizlemesi**: mesaj botun gerçekte gönderdiği biçimde (düz metin, embed, özel mesaj, butonlar) Discord markdown'ıyla (başlık, alıntı, liste, kod bloğu, spoiler, bağlantı, etiket hapları, özel emoji) çizilir. Anket, çekiliş ve gömülü mesaj formları da yazdıkça önizlenir. Otomasyonda **Simülasyonu Çalıştır** sonucu mini Discord akışı olarak oynatılır (tetikleyen mesaj, botun mesajı / DM'i, rol, tepki, alt başlık, silme; oynat / duraklat / adım / hız). Karşılama, özel komut, otomatik cevap, seviye, tekrarlı mesaj, doğum günü, bilet ve takviye sayfalarında önizlemenin altındaki **▶ Dene** olayı ve botun cevaplarını oynatır (tekrarlı mesajda aradaki süre atlanır); otomasyon şablonlarının **▶** düğmesi kayıtlı demosunu gösterir. Gömülü mesaj ve rol menüsü listelerinde yayın zamanı, değişmiş formda **TASLAK** etiketi. Ctrl+K paleti modül açıklamaları ve komutlarında, açık sayfanın ayar adlarında da arar (gizli sekmedeki ayara gider). Bot profili sayfasında sunucunun **varsayılan embed rengi** (özel komut ve bilet mesajları; önizlemeler de bu rengi gösterir). Doğrulama sayfasında **kurulum sihirbazı** (rol, #doğrulama kanalı, @everyone görünürlüğü, mevcut üyelere rol, mesaj; hepsi **geri alınabilir**). Sıralama sayfasında yönetici araçları (afiş, herkesin / bir üyenin XP'sini sıfırla ya da ayarla, "Sunucuya katıl" daveti) ve herkese açık davet sayfası `/davet/{kod}`. **Karşılama kanalı** (`/panel/sunucu/{id}/karsilama-kanali`): karşılama, kurallar, yetkililer, bağlantılar ve davet mesajları, yayınla / yerinde güncelle. Rol menüsü şablonlarına Bölgeler, Burçlar, Erişim; yeni otomasyon şablonları. Sistem sayfasında **süreler** (son 7 gün; bot yeniden başlasa da durur): komut ve düğmelerin ilk cevabı, `/çal` adımları, komutun tamamı, panel sayfaları; hedefi aşan satır kırmızı. Üst çubukta **bildirim zili** (yenilikler, son sağlık taraması). Panel ayarlarında **slash komut tanısı** ve yeniden eşitleme. **Emoji stüdyosu** (G14): emoji ve çıkartma listesi (boş yer sayısı), ad değiştirme, role kısıtlama, onaylı silme, yükleme (durağan resim 128×128'e kırpılır, 256 KB); parçalardan emoji oluşturucu ve 22 emojilik hazır galeri (AxBot'un kendi çizimleri, tek tıkla ekle) |
| Yardım | `/yardım` | Açılır menülü rehber: üyeler için 7, yöneticiler ('Sunucuyu Yönet') için 6 konu + tüm komut listesi |
| Haberler | `/akış haberler · haber-özeti` | Teknoloji, oyun, sinema, dizi haberleri + ücretsiz oyunlar; 5 dilde 34 kaynak, kaynak dili seçimi ya da seçilen dile YZ çevirisi, anahtar kelime süzgeci, tekrar süzgeci, tam/kompakt görünüm, anlık/günlük gönderim, haftalık özet; panelde "Haberler". **Kişisel haberler:** kanala gönderilen paneldeki ⚙️ Tercihlerim ile herkes kendi kategorilerini seçer, isterse özelden anlık / günlük özet alır (kişi başına saatte en fazla 6); 📰 Haberlerim yalnızca seçilen kategorileri sadece o üyeye gösterir |
| Kurulum | `/kurulum` | Eksik izinler, rol sırası, hangi özelliğin açık olduğu ve davet bağlantısı (yeni sunucuda ilk iş) |
| Auto-mod | `/automod durum · ayarla · kelime-ekle · kelime-sil · istisna-ekle · istisna-sil · spam-limiti` | 16 kural: yasaklı kelime (Türkçe + İngilizce), tekrarlanan yazı, davet, harici bağlantı (izinli alan adları), aşırı büyük harf / emoji / spoiler / bahsetme, zalgo, spam, **dolandırıcı bağlantı** (topluluk oltalama listesi 6 saatte bir indirilir, alt alan adları dahil; paylaşan üye süreli susturulur; kısaltılmış bağlantılarda yalnızca dikkat notu) ve **işaretli medya** (Discord'un içerik taramasının açık / şiddet içerikli dediği ekler; yaş sınırlı kanallarda çalışmaz. Kendine zarar içeriğinde üye cezalandırılmaz, yetkililere sessiz not düşülür, isteğe bağlı destek DM'i). İşaretli medya pano, klip, RP ve ModMail aktarımına kopyalanmaz. Her kuralın eylemi panelden seçilir (sil / uyar / sil + uyar). Muaf roller, kısıtlı kanallar (sadece komut / resim / video); düzenlenen mesajlar da kontrol edilir. **G9:** kanallar arası spam, ek sınırı, özel regex kalıpları, kara listedeki resimler (sağ tık → Resmi kara listeye al; boyut + tür ön elemesi, yalnız eşleşmede SHA-256), kelime içi yasaklı liste, **tuzak kanal** (yazanı at / yasakla / karantinaya al, vaka kaydı), acil kilit istisna kanalları, Yetkiliye bildir'de önem derecesi (yüksekte yetkili rolü etiketlenir), YZ moderatörüne sunucu kuralları. **Ele geçirilmiş hesap kalkanı** (varsayılan açık, karantina; yasak seçilebilir): Discord'un müstehcen dediği medya (yaş sınırlı kanallar hariç), 2 dakikada birçok kanala giden aynı resimler, en az 2 resimle dolandırıcı ifade (promo code, withdraw, casino, +18, @everyone…) görülünce mesajlar (yayılan kopyalar dahil) anında silinir, üye yasaklanır / atılır / karantinaya alınır, vaka açılır. **Küfür kumbarası:** küfür kuralına takılanın cüzdanından panelde seçilen tutar kesilir, sunucunun kumbarasında birikir |
| Moderasyon | `/mod yasakla · yasağı-kaldır · at · sustur · susturmayı-kaldır · uyar · uyarılar · uyarı-sil · uyarıları-sıfırla · karantina · karantina-kaldır · uyarı-cezası · log-kanalı · ses-çek · bağlantı-kes · ses-yetkilileri` | Vaka numarası, rol hiyerarşisi kontrolü, DM bildirimi, log kanalı; uyarı sayısına göre otomatik ceza (isteğe bağlı zaman penceresi: "son 1 saatte 3 uyarı"). **Uyarı puanı** (`uyar puan:`; otomatik cezalar puan toplamına bakar), **karantina** (roller saklanır, karantina rolü verilir, geri alınınca roller iade edilir; çıkıp giren yine karantinada), **sebep kısayolları** (panelde "kısa = tam metin"), sağ tık **Hızlı ceza** (üye ya da mesaja sağ tık → yetkiye göre düğmeler). **Ses kısayolları**: `ses-çek` üyeyi kendi kanalına taşır (varsayılan önce üye onaylar), `bağlantı-kes`, `ses-yetkilileri` seste olan yetkilileri kanal kanal listeler |
| Destek bileti | `/bilet kur · üstlen · ekle · çıkar · kapat · yeniden-aç · sil` | Buton ya da konu seçilen açılır menü ile özel kanal, "Üstlen" butonu, üye başına bilet sınırı, özel karşılama metni; kapatınca konuşma kaydı (.txt) log kanalına ve DM'e. İstenirse kapatılan bilet silinmez, saklanır (yeniden açılabilir). Hareketsiz bilet N saat sonra otomatik kapanır (1 saat önce uyarı); kapatınca açana 1-5 ⭐ memnuniyet sorusu (puanlar log kanalına, ortalama panelde). Panelde bilet istatistikleri (son 30 gün: ilk cevap ve çözüm süresi, yetkili başına sayılar); bilette sağ tık **YZ cevap taslağı** (yalnızca yetkiliye görünür). Panelden **açılış formu**: bilet açılmadan önce tek pencerede en fazla 5 soru (yazılı, seçim, onay, dosya); cevaplar biletin ilk mesajına, dosyalar ona ek olarak düşer |
| Seviye | `/seviye göster · sıralama · başarımlar · prestij · ödül ekle/sil/liste · muaf · xp ver/al` | `/seviye göster` resimli rütbe kartı gösterir. `/seviye sıralama dönem:` ile haftalık / aylık sıralama (yeni gelenler de yarışabilir); panelden sezon duyuru kanalı ve ilk üçe para ödülü. Redis'te canlı XP, 30 sn'de bir PostgreSQL'e toplu yedek. Panelden: duyuru yeri ve mesajı, TP oranı (x0.25–x3), role göre XP çarpanı (ör. takviyecilere 2 kat), ödül türü (biriktir / sadece en yüksek), XP listeleri (izin ya da yasak), herkese açık sıralama sayfası. Ses XP süzgeci: AFK kanalı, sesi kapalı/sağır ve kanalda yalnız geçen süre XP kazandırmaz. `/seviye prestij` XP'yi sıfırlayıp prestij yıldızı verir. Kartlar sekmesi: sunucunun varsayılan rütbe kartı (renk, arka plan, yazı tipi; üye kendi kartını seçmediyse) ve seviye atlama kartı. **G11:** hafta sonu XP çarpanı (1,5 / 2 / 3 kat). İsteğe bağlı: sunucudan ayrılanın XP'si silinir (kapalıyken saklanır, dönünce kaldığı yerden devam eder) |
| Starboard | `/starboard` · (panelden) | Eşiği geçen ⭐ mesajlar ayrı kanala kopyalanır (sahibinin ve botların yıldızı sayılmaz); panelden başka emojiler için 9 ek pano (ör. 😂 → komik anlar) |
| Etiketler | `/etiket göster · ekle · sil · liste` | Sohbette `!ad` yazınca kayıtlı metin gönderilir (bellekte önbellekli) |
| Öneriler | `/öneri gönder · kanal · yanıtla` | Butonla oylama, tartışma alt başlığı, sonuç DM'i |
| Davet takibi | `/davetler · davet-sıralama` | Kullanılan davet, kullanım sayısı karşılaştırmasıyla bulunur (botta 'Sunucuyu Yönet' gerekir); sahte (7 günden yeni) ve ayrılanlar ayrı sayılır. Panelde **Rol veren davet**: Discord'un kendi özelliğiyle davetle girene seçilen rolleri Discord verir; süre, kullanım sınırı, isteğe bağlı hedef kullanıcılar |
| Sayaç kanalları | `/sayaç ekle · sil · liste` | Üye / insan / bot / takviye / hedef / metin, ses ve toplam kanal / rol sayısı / bir roldeki üye sayısı / çevrimiçi üye ve çevrimiçi rekoru (Presence Intent açıksa) / kripto para fiyatı (CoinGecko); 10 dk'da bir güncellenir. **G10:** Bluesky takipçi sayacı |
| Doğum günleri | `/doğum-günü ayarla · sil · liste · yaklaşanlar · kanal` | Kutlama mesajı + bir günlük rol; panelden kutlama saati, mesaj şablonu, yaşlı mesaj (`{yaş}`) ve doğum yılı izni. **G10:** yetkili başkası adına girer / siler (`üye:`), doğum yılı zorunlu kılınabilir, katılım **yıldönümü** kutlaması |
| Geçici odalar | `/geçici-oda` · `/oda isim · limit · kilitle · aç · sahiplen · yasakla · yasağı-kaldır · at · gizle · göster · devret · sahip · temizle` | "Oda Oluştur" kanalına girene özel oda; boşalınca silinir (botta 'Üyeleri Taşı' gerekir). **G10:** panelden oda adı şablonu (`{kullanıcı}`, `{sayı}`), varsayılan kişi sınırı ve ses kalitesi |
| YouTube | `/youtube ekle · sil · liste` | Yeni video duyurusu; API anahtarı gerekmez (RSS, 5 dk) |
| Sosyal akışlar | `/akış ekle · sil · liste` | Bluesky (kullanıcı), RSS/Atom ve podcast paylaşımlarını duyurur; hesap ya da anahtar gerekmez, 5 dk'da bir. Özel metin (`{başlık} {bağlantı} {kaynak}`), rol etiketi. X / Instagram / TikTok açık akış sunmaz: `.env`'e `RSS_BRIDGE_URL` (RSSHub uyumlu köprü) yazılırsa kullanıcı adıyla eklenir. **G10:** Steam oyun güncellemeleri (uygulama kimliği ya da mağaza bağlantısı) |
| Arama | `/ara youtube · twitch · anime · manga · pokemon · sözlük · imgur · kripto · gaz` | YouTube (yt-dlp), Twitch (anahtar gerekir), Kitsu, PokéAPI, Urban Dictionary, Imgur (`IMGUR_CLIENT_ID` gerekir) |
| Emoji | `/emoji ekle · büyüt · sil` | Başka sunucunun emojisini ya da bir resim bağlantısını sunucuya ekler (botta 'İfade Oluştur' izni gerekir; silmek için 'İfadeleri Yönet') |
| Ekonomi | `/ekonomi bakiye · günlük · çalış · yatır · çek · gönder · soy · kullan · hediye-et · üret · piyango · görevler · prestij · meslek · işletme · zenginler` | Sunucuya özel para (🪙), cüzdan + banka, günlük seri bonusu; `/ekonomi çalış tür:` ile balık tutma ve madencilik (20 dakikada bir, nadir buluntular); `/ekonomi soy` üye seçilmeden çalıştırılırsa herkesin butonla katıldığı banka soygunu başlar. Panelden sunucuya özel para birimi adı/simgesi ve günlük banka faizi (binde, üye başına üst sınır). **G11:** kullanılabilir / sabit / rol ürünleri, stok, kişi başı sınır, çoklu alım, satın alma ve kullanma mesajı, alınca kullan; yetkili `/ekonomi-yönet ürün-ver · ürün-al`; kazanç artışları (gün + saat aralığı, %); en yüksek bahis ve oyun kanalları; haftalık rol maaşı; servete göre rol; panelden onaylı ekonomi sıfırlama; `çalış tür:` ile suç ve dilenme; saatlik piyango, sohbet sandığı, etkili ürünler (XP iksiri, asma kilit, ganimet kutusu, para kesesi), üretim tarifleri, günlük 3 görev, prestij (%10 / seviye), meslekler (vardiyaya göre açılır), boşta kazanan işletme, kayıpta geri ödeme artışı (`kayıp`), panelden para ikonu yükleme; çekilişte para + XP ödülü (yeniden çekmede de verilir) |
| Şans oyunları | `/ekonomi yazı-tura · slot · blackjack` | Blackjack butonlarla oynanır |
| Sahte borsa | `/ekonomi borsa fiyatlar · al · sat · portföy` | 6 hayali şirketin hissesi sunucu parasıyla alınıp satılır; fiyatlar saatte bir değişir |
| Mağaza | `/ekonomi mağaza · satın-al · envanter`, `/mağaza-yönet`, `/ekonomi-yönet` | Satılık roller ve ürünler; yönetici para ver/al/sıfırla |
| Doğrulama | `/doğrulama kur · kapat` | Butonla rol alma; isteğe bağlı toplama sorusu ya da resimli kod (captcha). Cevap Redis'te 5 dk. **Web doğrulama** (panelden): Doğrula butonu kişiye özel, 10 dk geçerli bir web bağlantısı verir; tarayıcı çerezinin ve IP'nin sunucuya özel tuzlu özeti 30 gün tutulur, aynı iz başka hesapta görülürse olay kanalına **olası alt hesap** uyarısı gider (rol yine verilir, karar yetkilinin). IP'nin nereden okunacağı `TRUSTED_PROXY` ile seçilir |
| Oyunlar | `/oyun xox · dört-bağla · adam-asmaca · bilgi-yarışması · müzik-yarışması · mayın-tarlası · kelime · taş-kağıt-makas · sayı-tahmin · hafıza · 2048 · othello · rus-ruleti · rumble · baskın · macera · satranç · evcil · çiftlik · gacha · klan` | Botla veya üyeyle; kazanana 🪙 ödül (saatte en fazla 6 ödüllü oyun); adam asmaca ve bilgi yarışması kanaldaki herkese açık. **G15:** 5×5 mayın tarlası, günlük Türkçe kelime (6 deneme, seri, harfsiz paylaşım), taş-kağıt-makas (gizli seçim), sayı tahmini, hafıza, 2048, Othello (bota karşı), oyuncak tabancayla Rus ruleti, rumble (eleme), haftalık boss baskını (saatte bir vuruş, hasara göre ödül havuzu), dallanan metin macerası; `/eğlence doğruluk-cesaret`'e "hangisini seçerdin", "hiç … yapmadım", "paranoya". **G15 2. kısım:** satranç (tam kurallar, bota karşı ya da üyeyle), evcil hayvan (besle/oyna), 4 tarlalı çiftlik, gacha kartları ve istek listesi, klanlar (ortak kasa, sıralama); `/ekonomi kumar-istatistik` |
| Eğlence | `/eğlence 8top · zar · seç · doğruluk-cesaret · anket · etkileşim · sıra · geri-sayım · bekleme-hatırlat` · `/oyun takım-ara` | Anket Discord'un yerleşik anketiyle; `etkileşim` ile GIF'li sarıl / okşa / tokat / dürt / el salla / beşlik / dans / kucakla; düğmeli sıra ve takım arama (dolunca herkesi etiketler); iptal edilebilir geri sayım; başka botların bekleme süresi bitince DM |
| Duyuru | `/duyuru gönder · düzenle` | Embed oluşturucu: metin açılan pencereye yazılır (çok satırlı), renk, görsel, rol etiketi |
| Otomatik cevap | `/otocevap ekle · sil · liste` | Kelime/tam/başında eşleşme, `{kullanıcı}`, kanal başına 5 sn bekleme; bellekte önbellekli |
| Rol menüleri | (panelden) | Emoji tepkisi, buton ya da açılır menüyle rol alma; tek seçim modu (renk rolleri); yetkili roller dağıtılamaz. Davranışlar: normal, doğrulama (yalnızca verir), ters (tepki rolü alır), bağlayıcı (geri alınamaz), geçici (süre sonunda geri alınır) |
| Özel komutlar | (panelden) `!ad` | Düz ya da gömülü cevap, özelden cevap, rol ver/al, role ve kanala kısıtlama, bekleme süresi, tetikleyen mesajı silme; regex tetikleyici ve değişkenler (`{kullanıcı}` `{isim}` `{kimlik}` `{sunucu}` `{kanal}` `{üye_sayısı}` `{argümanlar}` `{1}`–`{9}` `{rastgele:a/b}`) |
| Tekrarlı mesajlar | (panelden) | Seçilen kanala 5 dakika – 7 gün aralıkla aynı mesaj; kimseyi etiketlemez; "kanalı temizle" seçeneğiyle belirli aralıklarla kanal temizlenir (sabitlenenler kalır). **G10:** günün belli saatleri + hafta günleri, başlangıç / bitiş tarihi, "Şimdi dene", son gönderim hatasının nedeni |
| Gömülü mesajlar | (panelden) | Başlık, metin, renk, resimler ve alt yazıyla gömülü mesaj gönderme, sonradan düzenleme ve silme |
| Otomasyon | (panelden) | "Şu olunca şunu yap". Tetikleyiciler: mesaj gönderildi / düzenlendi / silindi, üye girişi / çıkışı, rol, tepki, alt başlık, yayın, sese girdi / çıktı, **zamanlı** (gün + saat), seviye atladı, başarım açıldı, otomasyonun kendi **düğmesine** basıldı. Koşullar: kanal, kategori, rol, rollerin hepsi / hiçbiri, belirli üyeler, metin (içersin / tam olarak / içermesin / başlasın), ek türü, cevap mı, tepki sayısı (= &gt; &lt;), hesap yaşı, sunucudaki süre; "ve" ya da "veya". Eylemler: mesaj (düğmeli), özel mesaj, cevap, yalnız tıklayana cevap, rol ver / al, XP ve para ver / al (tepki tetikleyicisinde istenirse tepki alan mesajın sahibine), tepki ekle / kaldır, sabitle, başka kanala alıntıyla kopyala, alt başlık aç / üyeyi ekle, takma ad öneki, susturma, mesajı sil, webhook, eylemleri bekletme (en fazla 24 sa). Hazır şablonlar (gg → XP, oyla sabitle, tepki alana ödül, yer imi, yalnız medya, seste rol, rol öneki, düğmeyle rol, her sabah duyuru…) |
| Başarımlar | `/seviye başarımlar · başarım-sıfırla` | 10 eylem türü: mesaj, tepki, ses dakikası, alt başlık açma / katılma, çekiliş, mağaza alımı, rol alma, takviye, doğum günü. 10 hazır başarım, her biri 4 kademeli (**Bronz → Gümüş → Altın → Elmas**; eski kazanımlar kademeye taşındı) + özel başarımlar (kendi kademeleriyle); ödül olarak rol ver / al, XP, para; son tarih, %75'te "az kaldı", duyuru yeri (kanal / DM) + yedek kanal, başarıma özel metin, geçmiş etkinliği say. **Nadirlik** kazanan üye oranından, günde bir: Yaygın (%50+) · Nadir (%10-50) · Destansı (%1-10) · Efsanevi (%1 altı). Kazanınca **resimli kart** (rozet, kademe, nadirlik) + "Başarımlarını gör" / "Başarım listesi" butonları (sayfa açık ve panel https ise). **Rozet oluşturucu** (4 şekil, renk, yazı ya da **kendi resmin** — https adresi; hazır başarımlar dahil, panelde "Rozetler" sekmesi; kademeli başarımda çerçeve kademe rengi). Herkese açık `/basarimlar/{sunucu}` sayfası: genel ilerleme, en nadir başarımlar, kademe eşikleri ve oranları, arama / sıralama; kartlar eşit boy, rengi ve zemini nadirliğe (üye sayfasında kazanılan kademeye) göre; üye sayfası: ilerleme %, kazanılan / eksik kademe, kilitli kartlar, kademeli çubuk ve "Sonraki: Gümüş — x / y". Aynı liste panelde "Görünüm" sekmesinde. Panelden ve komutla sıfırlama |
| Etkinlik planlama | `/etkinlik oluştur · liste · iptal` | Tarihli etkinlik mesajı, Katılıyorum / Belki / Katılmıyorum butonları, başlamadan 15 dk önce katılacaklara hatırlatma; aynı etkinlik Discord'un kendi **Etkinlikler** listesine de eklenir (iptalde silinir). Tekrarlanan etkinlik (her gün / her hafta…, yaz saatinde de aynı yerel saat), kontenjan, `/etkinlik zaman-bul` (ortak saat oylaması) ve `/etkinlik takvim`: Google / Apple Takvim'e eklenebilen gizli iCal (`.ics`) bağlantısı |
| Sunucu yedeği | `/yedek al · liste · yükle · sil` | Rol ve kanal yapısını kaydeder; geri yükleme yalnızca EKSİK rolleri ve kanalları oluşturur, hiçbir şeyi silmez (mesajlar ve kanala özel izinler yedeklenmez). Panelden zamanlanmış otomatik yedek (1/3/7/30 günde bir, son 3 saklanır) ve eklenti ayarlarını JSON olarak dışa / içe aktarma |
| ModMail | (panelden) | Üye bota özelden yazar; mesaj yetkili kanalında o üyeye ait alt başlığa düşer, yetkililer oradan cevaplar (`.` ile başlayan mesaj iç not, `!kapat` konuşmayı bitirir) |
| Yıkım koruması | (panelden) | Kısa sürede çok kanal / rol silen ya da açan, üye yasaklayan / atan yetkilinin yetkili rollerini alır (ya da atar / yasaklar); kimin yaptığı denetim kaydından okunur. Ek kalkanlar: güvenilmeyen birinin açtığı webhook silinir, eklediği bot atılır, bir role verdiği yönetici yetkisi ya da üyeye verdiği yetkili rol geri alınır. Kanal koruyucu: listedeki kanallar silinirse aynı ad, kategori, konu ve izinlerle yeniden açılır (koruma kapalı olsa da) |
| Discord AutoMod | (panelden) | Discord'un kendi kuralları: hazır filtreler (küfür, cinsel içerik, hakaret), en fazla 1000 yasaklı kelime (+ isteğe bağlı susturma), toplu etiket sınırı, spam; engellenenler bir kanala bildirilir. Mesaj Discord tarafında engellenir, bot kapalıyken de çalışır |
| Sunucu kilidi | `/koruma kilit` | Baskında bütün yazı kanallarında @everyone'ın yazmasını tek seferde kapatır; açınca her kanalın eski izni aynen geri gelir |
| Takma ad denetimi | (panelden, Moderasyon) | Küfürlü takma adları ve listede üste çıkmak için başa konan işaretleri (!, ., 0…) düzeltir; girişte ve ad değişince |
| Takviye teşekkürü | (panelden, Topluluk) | Sunucuya takviye yapana seçilen kanalda teşekkür mesajı ({kullanıcı}, {sayı}…) ve isteğe bağlı ek rol |
| Roller | `/rol otomatik · panel · bilgi · süreli-ver · süreli-al · süreliler · toplu · etiket-durumu` | Yeni üyelere otomatik rol, butonlu rol paneli, rol bilgisi; **süreli rol**: süre dolunca kendiliğinden geri alınır (bot kapalıyken dolanlar açılışta); `/rol toplu` bir rolü herkese / insanlara / botlara / bir rolün sahiplerine toplu verir ya da alır |
| Çekiliş | `/çekiliş başlat · bitir · yeniden-çek` · (panelden) | Butonla katılım, süre dolunca otomatik çekiliş; katılım şartları (gereken rol, en az seviye, hesap yaşı) ve katılımı 2 kez sayılan ek şans rolü. **G11:** kazanan başına ekonomi parası ödülü |
| Film / dizi / oyun önerisi | `/tavsiye film · dizi · oyun · ara` | Önce feelm.org (IPv6 üzerinden; bu ağdan IPv4 adreslerine ulaşılamıyor), ulaşılamazsa 10 dk boyunca: film/dizi TMDB'den (özet doğrudan Türkçe), oyun RAWG'dan (özet yapay zekâ ya da Google ile Türkçeye çevrilir); IMDb puanı IMDb'nin resmî günlük puan dosyasından; tür, yıl ve en düşük puana göre popüler ilk üç sayfadan rastgele öneri; 🎲 Başka öner butonu; kanalda son 30 öneri tekrar edilmez; yetişkin içerik atlanır. `.env`: `TMDB_API_KEY`, `RAWG_API_KEY` Hesaba kurulu uygulamayla DM'de ve başka sunucularda da çalışır |
| Vurgu bildirimi | `/vurgu ekle · sil · liste` | Üyenin seçtiği kelime (en fazla 10) görebildiği bir kanalda geçince özelden haber verilir; o kanalda son 5 dk'da yazdıysa ya da 5 dk içinde bildirim aldıysa verilmez |
| Moderatör notları | `/üye not-ekle · not-liste · not-sil` | Üyeye bildirilmeyen, yalnızca yetkililerin gördüğü notlar |
| Üye kaydı | `/üye kaydet · kayıtsız · kayıt-bilgi · kayıt-sayısı` (panelden, Üye kaydı) | Yeni üye **kayıtsız** rolüyle girer, kayıt kanalına karşılama + her kayıt rolü için buton (seste olan kayıt yetkilileri de yazılır). Yetkili isim / yaş yazar: takma ad biçime göre (`{tag} {isim} \| {yaş}`), kayıtsız rolü alınır, kayıt rolü verilir, loglanır. Kayıt rolleri sunucunun tanımladığı genel liste; en düşük yaş; isteğe bağlı **Kayıt ol** butonuyla kendi kendine kayıt. Geçmiş (eski isimler) ve yetkili başına sayılar (toplam / 7 gün, panelde sıralama) |
| Sunucu etiketi rolü | `/rol etiket-durumu` (panelden, Sunucu etiketi) | Sunucunun etiketini (Server Tag) profilinde taşıyan üyeye rol verir, çıkarınca alır; isteğe bağlı teşekkür mesajı ve log. Etiket üye mesaj yazınca bellekte denetlenir (mesaj başına ağ çağrısı yok); istenirse son 7 günde aktif üyeler saatte N kişi taranır |
| Klip kanalı (AxT Capture) | `/eğlence klipler` · (panelden) | Seçilen kanala gönderilen videolar sayılır ve sıralanır; AxT Capture'ın Discord webhook ayarına o kanalın webhook adresi yazılınca klipler tek tıkla gelir |
| Sağ tık menüsü | (Uygulamalar menüsü) | Mesaja sağ tık: Çevir (Türkçe), Buraya kadar özetle (son ~100 mesaj), YZ cevap taslağı, Yetkiliye bildir (önem derecesiyle), Resmi kara listeye al, Starboard'a ekle, Hızlı ceza. Üyeye sağ tık: Sicil, Not ekle, Hızlı ceza (üye). Slash komut sınırına sayılmaz |
| Yapay zekâ yardımcıları | (panelden) | Yapay zekâ moderasyonu: kelime listesinin kaçırdığı gizlenmiş küfürleri (“a.q”, “4mk”) yalnızca şüpheli mesajlarda modele sorar. Bilet asistanı: bileti açanın ilk mesajına sunucunun SSS metninden cevap vermeyi dener, bulamazsa yetkililere bırakır. İkisi de varsayılan kapalı. **Bilgi bankası** (panel → YZ): yöneticilerin yazdığı sunucu bilgileri; sohbette ve bilet asistanında soruyla ilgili maddeler kullanılır, burada olmayan sunucu bilgisi uydurulmaz |
| Sağlık ve bildirim | (panelden) · `GET /saglik` | Sağlık kontrolü sayfası silinmiş kanal / rol, eksik sunucu izni, ayarlı kanallarda botun eksik kanal izinleri (izin üzerine yazmaları dahil; mod log dahil) ve eksik anahtarları listeler; silinen rol / kanal temel ayarlardan kendiliğinden temizlenir. Kritik hatalar `ALERT_WEBHOOK_URL` webhook'una (yoksa bot sahibine özelden) gelir; `/saglik` dış izleyiciler içindir |
| Topluluk araçları | `/afk` · `/itiraf` · (panelden) | AFK bildirimi; sabit (yapışkan) mesajlar; sayma oyunu (rekor tutulur); kelime zinciri; adsız itiraflar (isteğe bağlı yetkili kaydı); kalıcı roller (30 gün içinde dönen üyeye eski rolleri); ses kanalında dakika başına XP; **G12:** günün sorusu / "hangisini seçerdin?" anketi (hazır Türkçe liste + kendi soruların, isteğe bağlı alt başlık), Pazartesi haftalık sunucu özeti, haftanın üyesi rolü, DISBOARD öne çıkarma teşekkürü + ödülü + 2 saat sonra hatırlatma; özete en çok tepki alanlar ve isteğe bağlı YZ yorumu; "teşekkürler @üye" ile itibar; `/kartım referans` (yıldız + yorum); yetkili `/üye mesai` (giriş / çıkış, haftalık rapor); `/rol etiket-paneli` (bekleme süreli rol etiketleme düğmesi); ek panolarda "yalnız resimler" ile galeri; şablonlarda `{saat}` / `{gün}` ile saate göre cevap |
| Çeviri ve yardım | `/çevir` · `/yardım` | Yapay zekâ ile çeviri; komutların kategorilere göre listesi |
| Hayvan yakalama | `/hayvan koleksiyon · sıralama · liste · kanal` | Seçilen kanalda 10-20 mesajda bir hayvan belirir; ilk basan yakalar (18 tür, 4 nadirlik, mevsimlik türler). `/hayvan takas` (takas ya da hediye), `/hayvan düello` (bahisli meydan okuma), `/hayvan sat · pazar` (sunucu pazarında ekonomi parasıyla alım satım) |
| Başvurular | `/başvuru form-ekle · panel · form-sil · form-liste · itiraz-kanalı` | Soru türleri: yazılı, tek / çoklu seçim, onay, dosya. 5 soruya kadar form Discord'un yeni form penceresinde tek adımda açılır (seçenek ve onay grupları, dosya yükleme; dosyalar yetkili kanalına ek olarak düşer), daha uzunu adım adım. Yetkili kanalında Kabul/Ret (+sebep), sonuç DM'i; yasak DM'inde itiraz butonu, kabulde yasak kalkar |
| Yapay zekâ | `/ai kanal-ekle · kanal-sil · karakter · durum · sıfırla · asistan · karakter-üret` · `/yaz` · `/oyun yz-yarışma · roast` | NVIDIA NIM veya Gemini (iki anahtar da tanımlıysa biri yanıt vermeyince diğerine geçilir); güncel bilgi için web araması (yerel SearXNG). Sunucu kişiliği, kanal başına karakter (8 hazır + 15 özel); `/yaz` tek seferlik metin yazdırır. **G13:** **AxBot Asistan** (`/ai asistan`: doğal dille kanal / rol açma, duyuru, karşılama, starboard, otomatik cevap; her plan onaylanır, "her zaman izin ver" adım türünü bir daha sormaz, silme yok; hızlı eylemler ve "sunucumda neler oluyor?"); karakter düzenleyici 2.0 (kişilik, sever / sevmez, ilgi alanları, bilgiler, yasak konular, tavır, evren, biyografi, cevap uzunluğu, argo) ve panelde **deneme sohbeti**; `/ai karakter-üret` rastgele kişilik; etiketlenince cevap verilen kanallar; role göre **aylık YZ kotası** (-1 sınırsız) ve kullanım sayaçları; YZ modülleri (spoiler koruması, kanal rehberi, bilet yönlendirici, YZ karşılama selamı, YZ bilgi yarışması, roast düellosu; hepsi varsayılan kapalı, dakikada 6 istek) |
| Gizlilik ve veri | `/bilgi gizlilik · verilerimi-sil · sunucu-verisini-sil` | Gizlilik metni (`/gizlilik`, İngilizcesi `/privacy` web sayfası); üye kendi verisini, sunucu sahibi sunucunun bütün verisini siler (bot sunucudan çıkar). Bot sunucudan çıkarılınca veriler 30 gün sonra kendiliğinden silinir. Komut adları Discord'u İngilizce kullananlara İngilizce görünür |
| Resim üretimi | `/hayal-et` | Yazdığın şeyin resmini çizer (NVIDIA NIM, FLUX.1-dev; `NVIDIA_API_KEY` ile). Sunucunun yasaklı kelimeleri ve modelin güvenlik süzgeci geçerli; üye başına 30 sn bekleme |
| Profil | `/kartım profil · rep · ayarla · sıfırla` | Profil: seviye kartı, bakiye, itibar, başarım sayısı ve katılım tarihi. İtibar günde bir kez verilir; `ayarla` ile kişisel seviye kartı rengi/arka planı Hesaba kurulu uygulamada görünür; sunucu verisi kullandığı için yalnızca AxBot'un olduğu sunucularda çalışır (başka yerde nazikçe söyler) |
| Kişisel rütbe kartı | `/kartım ayarla · sıfırla` | Üye kendi `/seviye göster` kartının vurgu rengini, arka plan resmini ve yazı tipini seçer; yöneticiler başkasınınkini sıfırlayabilir |
| Bot profili | (panelden) | Botun sunucuya özel takma adı, avatarı, afişi ve hakkında yazısı; durum ve etkinlik yazısı (bot sahibi, Sistem sayfası) |
| Yayın | `/yayın ekle · sil · liste` | Twitch / Kick canlı yayın duyurusu |
| Müzik | `/çal`, `/müzik geç · durdur · duraklat · devam · şimdi · sıra · ses · döngü · karıştır · ayrıl` | YouTube araması/bağlantısı, Spotify (şarkı/albüm/liste → YouTube'da aranır), SoundCloud; bağlantılar güvenlik için yalnızca bilinen müzik/video sitelerinden (YouTube, Spotify, SoundCloud, Bandcamp, Twitch, Vimeo…) kabul edilir; çalma listeleri (100 şarkıya kadar); 5 dk boşta kalınca veya kanal boşalınca ayrılır. `MUSIC_HELPER_TOKEN` doluysa **yardımcı müzik botu**: ana bot bir ses kanalında çalarken başka kanaldan gelen `/çal` isteğini ikinci bot karşılar. Çalan şarkı ses kanalının **durumuna** yazılır, müzik bitince silinir (panelden kapatılabilir; 'Ses Kanalı Durumunu Ayarla' izni). Şarkı adlarındaki "(Official Music Video)", "[Official Video]", "| Official Audio", "(Resmi Klip)" gibi ekler kartta, sırada, duyuruda ve ses kanalı durumunda gösterilmez ("(feat. X)", "(Remix)" kalır). Ses seviyesi kulağa doğal gelen (karesel) eğriyle uygulanır; son seviye sunucu başına saklanır, şarkı geçişinde, filtre değişiminde, otomatik çalmada ve yeniden başlatmada aynı kalır. Kartta ve `/müzik şimdi`'de kalan süre gerçek konumla (sarma, duraklatma, nightcore/vaporwave hızı, sonradan öğrenilen süre) hesaplanır. Panel "Müzik → Engeller": yönetici şarkı (YouTube bağlantısı / video kimliği / başlıkta geçen ifade) ve şarkıcı / kanal engeller; engelli şarkı `/çal`, liste, otomatik çalma ve radyo dahil sıraya girmez, üyeye nedeni söylenir; engel eklenince sıradaki engelliler çıkarılır, çalan şarkı engelliyse atlanır. "Sıraya eklendi" ve "listeden N şarkı eklendi" mesajları 20 sn sonra silinir, çalan şarkı kartı sohbetin en altına taşınır |
| Saat dilimi | `/saat-dilimi` | Üyenin kendi saat dilimi (varsayılan Türkiye); etkinlik saatleri buna göre okunur ve gösterilir. DM'de ve hesaba kurulu uygulamada da çalışır |
| Giriş kapısı ve panik modu | (panelden, Koruma) | Profil fotoğrafı olmayan hesapları ve yasaklı isim desenlerine (`*` joker, en fazla 25) uyanları kapıda atar. **Panik modu**: baskın algılanınca ya da yıkım koruması tetiklenince sunucuyu kilitler, baskın modunu açar, son 10 dk'da giren 7 günden yeni hesapları tarayıp yetkililere bildirir. İstenirse Discord tarafında davetleri ve üyeler arası DM'leri de süreli durdurur; Discord'un kendi baskın / DM spam tespiti olay kanalına bildirilir (istenirse panik başlatır). `/koruma baskın-bitir` ile biter |
| Ses kaydı | `/kayıt başlat · durdur` | Ses kanalını kaydeder; yalnızca **Kayda katıl** butonuna basanların sesi yazılır. Her konuşmacı ayrı dosya + herkesin karışık kaydı (48 kHz Opus). En fazla 6 saat; dosyalar 7 gün sonra silinir, panelden indirilir |
| Sesli komut | `/sesli-komut aç · kapat` | Konuşarak komut: cümleye **Ax** (ya da "bot") diye başla. Müzik: *geç, durdur, devam, önceki, sesi aç / kıs, karıştır, tekrarla, kapat, "tarkan çal"*; diğer: *zar at, yazı tura, saat kaç, "sor …"* (yapay zekâ). Yalnızca **Sesli komuta katıl**'a basanların sesi işlenir, kaydedilmez; konuşma `STT_URL`'deki servisle yazıya çevrilir (varsayılanı yerel Whisper, ses bilgisayardan çıkmaz). Bot duyduğunu ve sonucu yazı kanalına yazar. 3 saat sonra kendiliğinden kapanır. Yeni komut: `src/voice_command.rs` içindeki `FIXED` tablosuna bir satır |
| Müzik istatistiği | `/fm bağla · kopar · kim-dinliyor · taçlar · haftalık` | AxBot'ta dinlenen şarkıların istatistiği: sanatçıyı en çok kim dinliyor, sanatçı taçları, haftalık özet. `/fm bağla` ile ListenBrainz hesabına da yazılır (scrobble). `bağla` / `kopar` hesaba kurulu uygulamayla her yerde; istatistikler yalnızca AxBot'un olduğu sunucularda |
| Rol yapma (RP) | `/rp oluştur · sil · liste` | Üye karakter açar; `önek:metin` diye yazdığı mesaj silinip webhook ile karakterin adı ve avatarıyla yeniden gönderilir. Metindeki `[[2d6+3]]` zar ifadeleri atılıp sonucu yazılır. Karakterler bellekte; mesaj başına veritabanına gidilmez |
| Hub panelleri | `/ekonomi panel` · `/oyun panel` | Düğmeli kutu: her düğme aynı gruptaki bir alt komutu seçeneksiz çalıştırır (yalnızca paneli açan kullanır). Müzikte bu iş `/müzik şimdi` kartında |
| Modül aç/kapa | (panelden) | Panelde kapatılan modülün komutları o sunucuya kaydedilmez (üye görmez) ve eski istemciden gelse de çalışmaz. Varsayılan hepsi açık; çekirdek komutlar (ping, yardım, mod…) kapanmaz |
| Müzik+ | `/müzik 7-24 · otomatik · radyo · sözler · sar · sil · taşı · yönet dj-rol · yönet engel · liste-kaydet · liste-çal · listelerim · liste-sil · söyle · filtre · efekt` | 7/24 modu, benzer şarkılarla otomatik çalma (YouTube Mix), 7 canlı radyo, lrclib şarkı sözleri; DJ rolü (kontrol komutlarını role kısıtlar); kişiye özel kayıtlı çalma listeleri (10 liste, 50'şer şarkı); `/müzik söyle` yazdığını ses kanalında sesli okur (200 karakter); `/müzik filtre` bass boost / nightcore / vaporwave / 8D (sıradaki şarkıdan itibaren); `/müzik efekt` sunucunun ve Discord'un ses panosu seslerini müziğin üstüne çalar |

## Şablon dili

Özel komut, otomatik cevap ve otomasyon metinleri aynı şablon dilini kullanır (`src/script.rs`). Sözdizimi `{ad}`
ya da `{ad:argüman}`; iç içe yazılabilir, bilinmeyen `{…}` olduğu gibi kalır.

| Yazım | Ne yapar |
|---|---|
| `{kullanıcı}` `{isim}` `{kanal}` `{sunucu}`… | Değişkenler (hangi değişkenin olduğu özelliğe göre değişir) |
| `{1}`…`{9}`, `{argümanlar}` | Komuta yazılan argümanlar |
| `{rastgele:a\|b\|c}` · `{sayı:1-100}` | Rastgele seçim · rastgele sayı |
| `{küçük:…}` · `{büyük:…}` | Küçük / büyük harf |
| `{ata:ad=değer}` · `{$ad}` | Yalnızca bu çalışmada geçerli değişken |
| `{sayaç:ad}` · `{sayaç-oku:ad}` · `{sayaç-sıfırla:ad}` | Sunucuda kalıcı sayaç: bir artırıp göster · göster · sıfırla |
| `{eğer:SOL==SAĞ\|doğruysa\|yanlışsa}` | Koşul; `==` `!=` `>` `<` `>=` `<=` ya da `~` (içinde geçer). İki taraf sayıysa sayı olarak karşılaştırılır |

Örnekler:

```
Hoş geldin {kullanıcı}! Bugün {sayaç:karşılama}. gelen sensin.
{eğer:{1}==|Bir isim yaz: !selam <isim>|Selam {1}, {rastgele:nasılsın?|naber?|hoş geldin!}}
Zar: {sayı:1-6} · {eğer:{sayı:1-100}>90|🎉 Şanslı gün!|Bir dahaki sefere.}
```

Güvenlik: üyenin yazdığı metin (argümanlar, mesaj) hiçbir zaman şablon olarak yeniden işlenmez; işlem sayısı,
iç içe derinlik, çıktı uzunluğu ve sayaç sayısı sınırlıdır.

## Çalıştırma

Bot normal bir Windows programı olarak çalışır. Veritabanları (PostgreSQL, Redis) ve web araması
(SearXNG) arka planda Docker'da çalışır; onlarla uğraşmanız gerekmez.

| Ne yapmak istiyorsun | Nasıl |
|---|---|
| Botu başlat | **`Botu Başlat.cmd`** dosyasına çift tıkla |
| Botu durdur | Bot penceresini kapat (veya içinde Ctrl+C) |
| Arka planda başlat (pencere yok) | `Botu Başlat.cmd -Arkaplan` → durdurmak için `Botu Durdur.cmd` |
| Çökerse? | Bot bir bekçiyle (`scripts\run-bot.cmd`) çalışır: beklenmedik kapanışta 10 sn sonra kendiliğinden açılır; Botu Durdur ya da pencereyi kapatmak kalıcı durdurur |
| Logları gör | Bot penceresi veya `logs\bot.YYYY-MM-DD.log` (son 7 gün) |

`Botu Başlat.cmd` sırasıyla: Docker Desktop kapalıysa açar, servisleri başlatır, kod değiştiyse
botu yeniden derler (`cargo build --release`) ve botu kendi penceresinde açar. Pencereyi kapatmak
botu düzgünce kapatır (bekleyen XP kaydedilir).

Gerekenler: [Rust](https://rustup.rs), Docker Desktop ve Visual Studio Build Tools (C++ ve CMake).
Müzik için ayrıca `yt-dlp`, `deno` (YouTube koruması için) ve `ffmpeg` (SoundCloud, filtreler, efektler) PATH'te ya da proje içindeki
`tools\` klasöründe olmalı: `winget install yt-dlp.yt-dlp DenoLand.Deno Gyan.FFmpeg`. yt-dlp'yi güncel tutun
(`yt-dlp -U` veya `winget upgrade yt-dlp.yt-dlp`); YouTube değiştikçe eski sürümler çalışmaz. SSD'yi yormamak için `tools\` klasörüne
yt-dlp'nin `yt-dlp_win.zip` paketini açın (`yt-dlp.exe` + `_internal\`): tek dosyalık `yt-dlp.exe` her şarkıda kendini diske ~29 MB açar.

Servisleri elle yönetmek için:

```bash
docker compose --profile arama up -d --wait   # PostgreSQL + Redis + SearXNG (sadece 127.0.0.1)
# SearXNG yalnızca `--profile arama` ile başlar; Botu Başlat .env'de SEARXNG_URL doluysa bunu kendisi ekler.
docker compose down              # durdur (veriler volume'larda kalır)
```

İstenirse bot da Docker'da çalıştırılabilir (exe ile **aynı anda değil**; aynı token ile iki bot bağlanır):
`docker compose --profile docker up -d --build`

## Web paneli

Bot `WEB_BIND` adresinde (varsayılan `127.0.0.1:8080`) bir web sunucusu açar: `/panel` (yönetim) ve
`/itiraz/<anahtar>` (ban itirazı). Giriş Discord'dan: `/panel` komutu tek kullanımlık, 10 dk geçerli bir
bağlantı verir; oturum Redis'te 7 gün tutulur, formlar CSRF korumalıdır. `.env`'e `DISCORD_CLIENT_SECRET` yazılırsa giriş sayfasında
"Discord ile giriş yap" düğmesi de çıkar (Developer Portal → OAuth2 → Redirects'e Sistem sayfasında yazan `…/panel/oauth` adresi eklenmeli). Bot sahibi (Developer Portal'daki
sahip/takım) durum kartlarını, canlı logları ve yeniden başlatmayı görür; diğerleri sadece 'Sunucuyu Yönet'
izni olan sunucuları. Sunucuda (Docker) `tunnel` servisi (cloudflared hızlı tünel, hesapsız) dışarıya
`https://….trycloudflare.com` adresi verir; bot adresi `TUNNEL_METRICS_URL/quicktunnel`'dan öğrenir.
Sabit adres istenirse `WEB_PUBLIC_URL`. Panel arayüzü Pico CSS ile yazılmıştır (`src/panel/pico.min.css`, dış kaynak yüklenmez).

Web doğrulamada ziyaretçi IP'si `TRUSTED_PROXY` ayarına göre okunur: `cloudflare` yalnızca tünelden (yerel/özel ağdan) gelen bağlantıdaki `cf-connecting-ip` başlığına güvenir; `none` bağlantının kendi adresini kullanır ve yerel/özel adresleri iz saymaz. `x-forwarded-for` hiç okunmaz (istemci kendisi yazabilir).

## 7/24 sunucuda çalıştırma

**Güncelleme:** `Sunucu Güncellemesi Hazırla.cmd` → `dist\AxBot-guncelleme.tar.gz` (veritabanı yedeği yok) →
arkadaşın aynı komutlarla kurar; sunucudaki veriler korunur. Panelde **Sistem → Derleme** tarihi değişir.

**Başkasının sunucusu (dosyaları o yükler):** `Sunucu Paketi Hazırla.cmd` → `dist\AxBot-sunucu.tar.gz`
(hazır x86_64 imaj + veritabanı yedeği + `.env` + `kur.sh` + `BENIOKU.txt`). Sunucuda:
`tar -xzf AxBot-sunucu.tar.gz && cd AxBot-sunucu && sudo bash kur.sh`. Bot `/opt/axbot`'a kurulur,
dışarıya port açmaz (`deploy/docker-compose.sunucu.yml`), gece 03:30 yedek alır. Güncellemede aynı
paket yeniden kurulur; sunucudaki veriler korunur. ARM sunucuda imaj orada derlenir.

**SSH erişimin varsa:** `deploy\sunucuya-gonder.ps1 -Sunucu root@IP [-Port 22] [-VeriTasi]`
(anahtarı kendisi oluşturur, şifre bir kez sorulur; Docker yoksa `deploy/server-setup.sh`'ı çalıştırır).

Her iki yolda da bot sunucuya taşınınca bu bilgisayarda kapatılmalı (aynı token ile iki bot olur);
SSH betiği `.sunucuda-calisiyor` dosyası bırakır ve `Botu Başlat.cmd` artık açmaz.
YouTube veri merkezi IP'lerini sık engeller. Bot engeli görünce şarkıyı kendiliğinden SoundCloud'da arar (aynı ad, yakın süre; remix ve 30 sn'lik önizleme alınmaz); orada kaydı olmayan şarkı çalınamaz.

## Yapılandırma (`.env`)

`.env.example` dosyasını `.env` olarak kopyalayıp doldurun. `.env` asla paylaşılmamalı.

| Değişken | Zorunlu | Açıklama |
|---|---|---|
| `DISCORD_TOKEN` | ✅ | Developer Portal → Bot → Token |
| `DEV_GUILD_ID` | | Doluysa komutlar sadece bu sunucuya kaydedilir (test için). Boşsa bot bulunduğu **her sunucuya** anında kaydeder; yeni eklendiği sunucuya da katıldığı an (itiraz sunucuları hariç). Başka sunucuya ekleme: `SUNUCUYA-EKLEME.md`, kurulum kontrolü: `/kurulum` |
| `POSTGRES_*`, `DATABASE_URL`, `REDIS_PASSWORD`, `REDIS_URL` | ✅ | Docker'da adresler otomatik ayarlanır |
| `NVIDIA_API_KEY` / `GEMINI_API_KEY` | | Yapay zekâ (biri yeterli) |
| `AI_MODEL`, `AI_FALLBACK_MODEL`, `AI_PROVIDER`, `AI_SYSTEM_PROMPT` | | Varsayılan: `nvidia/nemotron-3.5-super-vl-120b-a12b` / `gemini-flash-lite-latest`; yedek sırası asıl model → `AI_FALLBACK_MODEL` (`nvidia/nemotron-3.5-lightning-30b-a3b`) → Gemini |
| `SEARXNG_URL`, `SEARXNG_SECRET` | | Yapay zekânın web araması (üyelik gerektirmez) |
| `TAVILY_API_KEY` | | SearXNG yerine Tavily kullanmak için |
| `STT_URL`, `STT_MODEL`, `STT_API_KEY` | | Sesli komut: OpenAI uyumlu konuşma→yazı servisi (sonunda `/audio/transcriptions` olmadan). Yerel Whisper için `http://127.0.0.1:8000/v1` (Botu Başlat docker-compose'daki `whisper` servisini açar; model ~500 MB ilk sesli komutta iner, o komut birkaç dakika gecikir). Model varsayılanı `Systran/faster-whisper-small`; Groq/OpenAI için adres + anahtar. Boşsa sesli komut kapalı |
| `DATABASE_MAX_CONNECTIONS` | | Veritabanı bağlantı sınırı (varsayılan 10; PostgreSQL 20'ye kadar açar) |
| `MUSIC_RAM_CACHE_MB` | | Müzik RAM önbelleği (varsayılan 32 MB, en fazla 1024; `0` kapatır) |
| `TWITCH_CLIENT_ID/SECRET`, `KICK_CLIENT_ID/SECRET` | | Yayın duyuruları |
| `MUSIC_HELPER_TOKEN` | | İkinci (yardımcı) müzik botunun token'ı (Developer Portal'da ayrı uygulama) |
| `WEB_BIND`, `WEB_PUBLIC_URL` | | Web sunucusunun dinlediği adres (varsayılan `127.0.0.1:8080`) ve sabit dış adresi |
| `TRUSTED_PROXY` | | Web doğrulamada IP kaynağı: `cloudflare` \| `none`. Boşsa tünel (`TUNNEL_METRICS_URL`) varsa `cloudflare`, yoksa `none` |
| `RUST_LOG` | | Log seviyesi, örn. `info,serenity=warn,sqlx=warn` |
| `LOG_DIR` | | Log dosyalarının klasörü (varsayılan `logs`); boşsa sadece konsola yazılır |

Discord Developer Portal → Bot → **Message Content Intent** açık olmalı (auto-mod ve yapay zekâ için).

## Geliştirme

```bash
cargo run                        # debug modunda çalıştır (servisler docker compose ile açık olmalı)
cargo test                       # birim testleri
cargo clippy --all-targets -- -W clippy::unwrap_used -W clippy::expect_used
```

Gerçek API'lerle yapay zekâ + arama testi:
`cargo test live_ai_answers_with_current_info -- --ignored --nocapture`

## Mimari

```
src/
├── main.rs           başlatma, framework, güvenli kapanış (Ctrl+C, pencere kapatma, SIGTERM)
├── config.rs         .env → tip güvenli yapılandırma (gizli değerler loglanmaz)
├── telemetry.rs      konsol + günlük dönen log dosyaları
├── data.rs           paylaşılan durum (PgPool, Redis, modül önbellekleri)
├── net.rs            ortak HTTP istemcisi (IPv4 öncelikli, önbellekli DNS)
├── db/  cache/       PostgreSQL havuzu + migration'lar, Redis bağlantısı
├── events/           merkezi gateway event yönlendiricisi
├── automod/          regex filtre (bellekte derlenmiş), Redis spam sayacı
├── moderation/ modlog/  vaka kaydı, hiyerarşi, süre ayrıştırma, log kanalı
├── tickets/          buton etkileşimleri, konuşma kaydı
├── leveling/         Lua script ile atomik XP, toplu PostgreSQL yedeği
├── ai/               NIM/Gemini, araç çağırma ile web araması, sohbet geçmişi (Redis)
├── streams/          Twitch Helix / Kick API, periyodik kontrol
├── music/            songbird (DAVE şifreli ses), yt-dlp, kuyruk ve olaylar
└── commands/         slash komutlar
migrations/           sqlx migration'ları (binary'ye gömülür, açılışta uygulanır)
```

Kurallar: hiçbir yerde `.unwrap()` / `.expect()` yok; hatalar `anyhow` / `thiserror` ile
taşınır ve `tracing` ile loglanır. Mesaj başına işlemler (auto-mod, XP) veritabanına gitmez.
