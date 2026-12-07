// Panel önizleme çizicisinin (src/panel/discord.js) markdown ayrıştırıcısı için test. Bağımlılık yok:
//   node scripts/test-discord.js
"use strict";
const assert = require("node:assert/strict");
const D = require("../src/panel/discord.js");

const ctx = { user: "Ayşe" };
const inline = (s) => D.inline(s, ctx);

// Biçimler ve iç içe kalın / italik.
assert.deepEqual(inline("**a *b* c**"), [{ t: "b", c: ["a ", { t: "i", c: ["b"] }, " c"] }]);
assert.deepEqual(inline("__u__ ~~s~~ `k*od*`"), [{ t: "u", c: ["u"] }, " ", { t: "s", c: ["s"] }, " ", { t: "code", text: "k*od*" }]);
assert.deepEqual(inline("||gizli||"), [{ t: "spoiler", c: ["gizli"] }]);
// Kelime içindeki alt çizgi italik değildir.
assert.deepEqual(inline("ad_soyad_x"), ["ad_soyad_x"]);
assert.deepEqual(inline("_eğik_"), [{ t: "i", c: ["eğik"] }]);

// Bağlantılar yalnızca http(s); javascript: düz metin kalır.
assert.deepEqual(inline("[tık](https://a.com/x)"), [{ t: "a", href: "https://a.com/x", c: ["tık"] }]);
assert.deepEqual(inline("[tık](javascript:alert(1))"), ["[tık](javascript:alert(1))"]);
assert.deepEqual(inline("bak: https://a.com/x."), ["bak: ", { t: "a", href: "https://a.com/x", c: ["https://a.com/x"] }, "."]);

// Etiket hapları ve değişkenler.
assert.deepEqual(inline("{kullanıcı} <#1> <@&2>"), [
  { t: "pill", text: "@Ayşe" }, " ", { t: "pill", text: "#kanal" }, " ", { t: "pill", text: "@rol" }
]);
assert.deepEqual(inline("<:ok:123>"), [{ t: "emoji", id: "123", anim: false, text: ":ok:" }]);

// Bloklar: başlık, alt yazı, alıntı, liste, kod bloğu, paragraf satırları.
assert.deepEqual(D.parse("# Baş\n-# alt", ctx), [{ t: "h1", c: ["Baş"] }, { t: "sub", c: ["alt"] }]);
assert.deepEqual(D.parse("> a\n> b\nc", ctx), [
  { t: "quote", c: [{ t: "p", c: ["a", "\n", "b"] }] },
  { t: "p", c: ["c"] }
]);
assert.deepEqual(D.parse("- x\n- **y**", ctx), [{ t: "ul", items: [["x"], [{ t: "b", c: ["y"] }]] }]);
assert.deepEqual(D.parse("3. x\n4. y", ctx), [{ t: "ol", start: 3, items: [["x"], ["y"]] }]);
assert.deepEqual(D.parse("```js\nlet *a* = 1;\n```\nson", ctx), [{ t: "pre", text: "let *a* = 1;" }, { t: "p", c: ["son"] }]);
assert.deepEqual(D.parse(">>> a\nb", ctx), [{ t: "quote", c: [{ t: "p", c: ["a", "\n", "b"] }] }]);
// `#başlık` (boşluksuz) başlık değildir.
assert.deepEqual(D.parse("#etiket", ctx), [{ t: "p", c: ["#etiket"] }]);

// Buton tanımı.
assert.deepEqual(D.buttons("🔒 Kapat:danger|Üstlen|x:bilinmeyen"), [
  { label: "🔒 Kapat", style: "danger" }, { label: "Üstlen", style: "secondary" }, { label: "x:bilinmeyen", style: "secondary" }
]);
assert.deepEqual(D.buttons(undefined), []);

console.log("discord.js: tüm testler geçti");
