# serenity 0.12.5 — AxBot yaması

crates.io'daki `serenity` 0.12.5'in kopyası (ISC lisansı, `LICENSE.md`). `Cargo.toml`'daki `[patch.crates-io]` ile kullanılır.
`examples/` klasörü silindi. Değişiklikler (hepsi `AxBot yaması` yorumuyla işaretli):

- `src/model/channel/attachment.rs`: `Attachment.flags: u64` (ek bayrakları; içerik tarama bitleri 16 / 64 / 128).
- `src/model/channel/embed.rs`: `Embed.flags: u64` (yalnızca okunur, `skip_serializing`: kopyalanan embed'le Discord'a gitmez).
- `src/builder/create_embed.rs`: `CreateEmbed::default` yeni alanı doldurur.
- `src/model/application/modal_interaction.rs`: `ModalInteractionData` önce ham okunur (`RawModalInteractionData`);
  `components` yalnızca Action Row satırları, yeni `raw_components` (Label 18 ve içindeki bileşenler) ve `resolved` (yüklenen dosyalar).
  Yamasız serenity Label'lı form cevabını çözemez ve etkileşim sessizce düşer.

Neden: serenity bilinmeyen alanları atıyor ve ham gateway JSON'una erişim vermiyor; mesaj başına ağ çağrısı yapmadan
Discord'un içerik tarama bayraklarını okumanın tek yolu bu. serenity sürümü yükseltilirken bu yamalar yeniden uygulanmalı
(ya da üst sürümde alan varsa kopya kaldırılmalı).- `src/lib.rs`: `#![allow(warnings)]` (crates.io bağımlılıklarında olduğu gibi derleyici uyarıları gizli).
- `src/http/client.rs`: `INTERACTION_RESPONSE_HOOK`; `create_interaction_response` başarılı olunca etkileşim, cevap türü ve isteğin başladığı anla çağrılır (ilk cevap süresi, `src/timings.rs`).
