//! Bildirim merkezi (G6.6): üst çubuktaki zil. Kaynaklar: bot yenilikleri (aşağıdaki liste) ve son sağlık
//! taramasında bulunan sorun sayısı (tarama pahalı olduğu için sonucu Redis'te bir gün tutulur; zil yalnızca onu okur).
//! Yayınlanmamış değişiklikler tarayıcıdadır: sayfadaki "kaydedilmedi" işareti (bkz. shell.js) onları gösterir.

use std::fmt::Write as _;

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Response};
use poise::serenity_prelude::{GuildId, UserId};

use super::auth;
use super::can_manage;
use super::pages::{layout, GuildNav, Nav, Page};
use crate::web::{escape, WebState};

/// Yenilikler, en yenisi önce. Yeni maddeyi en üste ekle: "görüldü" işareti, kişinin gördüğü madde sayısıdır.
pub const UPDATES: &[(&str, &str, &str)] = &[
    ("2026-12-21", "Müzik kumandası tamamlandı", "Müzik sayfasındaki \"Şu an çalan\" sekmesinden şarkı ekle, çubuğu sürükleyip sar, şarkıyı tekrarlat ve sırayı karıştır."),
    ("2026-12-21", "Önizlemeler anında", "Karşılama kartı, rütbe kartı, seviye atlama kartı ve başarım rozetleri kaydetmeden, sen değiştirdikçe yeniden çizilir; sekme değiştirince o sekmenin mesajı önizlenir."),
    ("2026-12-21", "Herkese açık durum sayfası", "Panel adresinin sonuna /durum yaz: botun çalışıp çalışmadığını ve son 7 günün cevap hızını giriş yapmadan herkes görür."),
    ("2026-12-21", "Panel telefona kurulabilir", "Paneli telefonda aç, tarayıcı menüsünden \"Ana ekrana ekle\"yi seç: panel kendi simgesiyle, tam ekran açılır."),
    ("2026-12-21", "Yetkili gelen kutusu", "Bekleyen başvurular, yasak itirazları, üye bildirimleri ve otomatik moderasyon yakalamaları panelde tek sayfada; onayla, reddet ya da mesajı oradan sil."),
    ("2026-12-21", "Ayar geçmişi, anında kayıt ve canlı akış", "Panelden yapılan son 100 ayar değişikliği kimin yaptığıyla listelenir ve tek tıkla geri alınır; modül ayarları sayfa yenilenmeden kaydedilir; sunucu sayfasında olaylar canlı akar."),
    ("2026-12-09", "Satranç, evcil hayvan, çiftlik, gacha ve klanlar", "/oyun satranç, evcil, çiftlik, gacha (istek listesiyle) ve klan geldi; /ekonomi kumar-istatistik şans oyunlarındaki kâr/zararını gösterir."),
    ("2026-12-09", "Yeni oyunlar", "Mayın tarlası, günlük kelime, taş-kağıt-makas, sayı tahmini, hafıza, 2048, Othello, Rus ruleti, rumble, haftalık boss baskını ve metin macerası; doğruluk-cesaret'e üç yeni mod."),
    ("2026-12-08", "Emoji stüdyosu", "Panelde sunucu emojileri ve çıkartmaları: boş yer sayısı, ad değiştirme, role kısıtlama, onaylı silme, kırpmalı yükleme, parçalardan emoji oluşturucu ve tek tıkla eklenen hazır galeri."),
    ("2026-12-08", "Yapay zekâ: AxBot Asistan", "/ai asistan ile doğal dilden sunucu yönetimi (onaylı, silme yok), karakter düzenleyici 2.0 ve panelde deneme sohbeti, rastgele kişilik, etiket kanalları, role göre aylık YZ kotası, spoiler koruması, kanal rehberi, bilet yönlendirici, YZ karşılama, YZ yarışması ve roast düellosu."),
    ("2026-12-08", "Topluluk etkileşimi", "Günün sorusu ve “hangisini seçerdin?” anketi, haftalık sunucu özeti, haftanın üyesi rolü, DISBOARD hatırlatıcısı, GIF'li etkileşimler, takım arama, sıra, geri sayım, referans, teşekkür puanı, mesai, rol etiketleme paneli, bekleme hatırlatıcısı, galeri ve saate göre cevap."),
    ("2026-12-08", "Ekonomi 2.0", "Kullanılabilir ürünler, stok ve kişi başı sınır, hediye, kazanç artışları, oyun kanalları ve bahis sınırı, haftalık maaş, servet rolleri, suç / dilen, piyango, sohbet sandığı, XP iksiri, asma kilit, ganimet kutusu ve üretim, günlük görevler, prestij, meslekler, işletme, para ikonu yükleme, çekilişte para ve XP ödülü, hafta sonu XP."),
    ("2026-12-08", "Zamanlama ve bildirimler", "Tekrarlı mesajlarda saat, gün ve tarih aralığı; Steam akışı; Bluesky, Reddit, Steam oyuncu ve “oyunu oynayan üyeler” sayaçları; doğum günü yaklaşanlar ve yıldönümü kutlaması; geçici oda varsayılanları."),
    ("2026-12-08", "Moderasyon eklemeleri", "Tuzak kanal, kanallar arası spam, ek sınırı, özel regex kalıpları, resim kara listesi, kelime içi yasaklı liste, bildirim önemi, acil kilit istisnaları ve kurallara bakan yapay zekâ moderasyonu."),
    ("2026-12-08", "Otomasyon 2.0", "Yeni tetikleyiciler (düğme, düzenleme, silme, ses, zamanlı, seviye, başarım), “ve / veya” koşulları, XP / para, sabitleme, kopyalama, takma ad, susturma, bekletme eylemleri ve 13 yeni şablon."),
    ("2026-12-08", "Başarımlar 2.0 ve kartlar", "10 eylem türü, kademeli başarımlar, para / rol alma ödülleri, rozet oluşturucu, herkese açık başarım sayfası; sunucunun varsayılan rütbe kartı ve seviye atlama kartı."),
    ("2026-12-07", "Kurulum araçları", "Doğrulama kurulum sihirbazı (geri alınabilir), sıralama sayfasında afiş / XP sıfırlama / \"Sunucuya katıl\", yeni rol menüsü ve otomasyon şablonları, slash komut tanısı."),
    ("2026-12-07", "Canlı önizlemeler", "Mesaj, embed, anket, çekiliş ve otomasyonlar Discord görünümünde önizlenir; ▶ Dene ile akış oynatılır. Ctrl+K ayarların içinde de arar."),
    ("2026-12-03", "Form 2.0 ve kayıt", "Başvuru formları (Form 2.0), rol veren davetler, üye kaydı, sunucu etiketi rolü ve ses kısayolları."),
    ("2026-12-02", "Panel yenilendi", "Yeni panel tasarımı, rütbe ve grafik kartları, güvenlik olayları ve oltalama listesi."),
];

const HEALTH_TTL_SECS: u64 = 86_400;

fn seen_key(user: UserId) -> String {
    format!("panel:yenilik:{user}")
}

fn health_key(guild_id: GuildId) -> String {
    format!("panel:saglik:{guild_id}")
}

/// Sağlık sayfası taramayı bitirince sorun sayısını yazar.
pub async fn remember_health(state: &WebState, guild_id: GuildId, problems: usize) {
    let mut conn = state.redis.clone();
    let _: redis::RedisResult<()> = redis::cmd("SET").arg(health_key(guild_id)).arg(problems).arg("EX").arg(HEALTH_TTL_SECS).query_async(&mut conn).await;
}

/// Görülen madde sayısına göre yeni yenilik sayısı.
fn unseen(seen: usize) -> usize {
    UPDATES.len().saturating_sub(seen)
}

async fn seen(state: &WebState, user: UserId) -> usize {
    let mut conn = state.redis.clone();
    redis::cmd("GET").arg(seen_key(user)).query_async::<Option<usize>>(&mut conn).await.ok().flatten().unwrap_or(0)
}

async fn counts(state: &WebState, user: UserId, guild: Option<GuildId>) -> (usize, Option<usize>) {
    let seen = seen(state, user).await;
    let mut conn = state.redis.clone();
    let health = match guild {
        Some(g) => redis::cmd("GET").arg(health_key(g)).query_async::<Option<usize>>(&mut conn).await.ok().flatten(),
        None => None,
    };
    (unseen(seen), health)
}

/// Üst çubuktaki zil bağlantısı (sayı rozetiyle).
pub async fn bell(state: &WebState, user: UserId, guild: Option<GuildId>) -> String {
    let (news, health) = counts(state, user, guild).await;
    let total = news + health.unwrap_or(0);
    let href = guild.map_or_else(|| "/panel/bildirimler".to_owned(), |g| format!("/panel/bildirimler?sunucu={g}"));
    let badge = if total > 0 { format!("<span class=\"bellnum\">{}</span>", total.min(99)) } else { String::new() };
    format!("<a class=\"bell\" href=\"{href}\" title=\"Bildirimler\" aria-label=\"Bildirimler ({total})\">{}{badge}</a>", super::icons::icon("bell"))
}

#[derive(serde::Deserialize)]
pub struct Params {
    sunucu: Option<u64>,
}

/// `GET /panel/bildirimler`: listeyi gösterir ve yenilikleri görüldü sayar.
pub async fn page(State(state): State<WebState>, headers: HeaderMap, Query(params): Query<Params>) -> Response {
    let Some(session) = auth::session(&state, &headers).await else {
        return auth::login_required();
    };
    let mut guild = params.sunucu.filter(|g| *g != 0).map(GuildId::new);
    if let Some(g) = guild {
        if !can_manage(&state, session.user, g).await {
            guild = None;
        }
    }
    let (fresh, health) = counts(&state, session.user, guild).await;
    let mut conn = state.redis.clone();
    let _: redis::RedisResult<()> = redis::cmd("SET").arg(seen_key(session.user)).arg(UPDATES.len()).query_async(&mut conn).await;

    let mut body = String::from("<h1>🔔 Bildirimler</h1>");
    if let Some(g) = guild {
        body.push_str("<h2>Sunucu</h2>");
        match health {
            Some(0) => body.push_str("<div class=\"box\">✅ Son sağlık taramasında sorun bulunmadı.</div>"),
            Some(n) => {
                let _ = write!(body, "<div class=\"box warn\">⚠️ Son sağlık taramasında <b>{n}</b> sorun bulundu. <a href=\"/panel/sunucu/{g}/saglik\">Sağlık kontrolünü aç →</a></div>");
            }
            None => {
                let _ = write!(body, "<div class=\"box\">Son bir günde sağlık taraması yapılmadı. <a href=\"/panel/sunucu/{g}/saglik\">Şimdi tara →</a></div>");
            }
        }
    }
    body.push_str("<h2>Yenilikler</h2>");
    for (index, (date, title, text)) in UPDATES.iter().enumerate() {
        let new = if index < fresh { " <span class=\"badge\">YENİ</span>" } else { "" };
        let _ = write!(body, "<div class=\"box\" style=\"margin-bottom:10px\"><small>{date}</small>{new}<h3 style=\"margin:4px 0\">{}</h3><p style=\"margin:0\">{}</p></div>", escape(title), escape(text));
    }
    let name = guild.and_then(|g| state.cache.guild(g).map(|x| x.name.clone())).unwrap_or_default();
    let nav = guild.map(|id| GuildNav { id, name: &name, active: "" });
    Html(layout(&state, &session, Nav::Home, nav, Page { title: "Bildirimler", body }).await).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_are_newest_first_and_dated() {
        assert!(UPDATES.windows(2).all(|w| w[0].0 >= w[1].0));
        assert!(UPDATES.iter().all(|(d, ..)| d.len() == 10 && d.as_bytes()[4] == b'-'));
    }

    #[test]
    fn counts_unseen_updates() {
        assert_eq!(unseen(0), UPDATES.len());
        assert_eq!(unseen(UPDATES.len()), 0);
        assert_eq!(unseen(UPDATES.len() + 5), 0);
        assert_eq!(unseen(UPDATES.len() - 1), 1);
    }
}
