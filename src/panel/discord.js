/* Mini Discord: panel önizlemelerinin tek çizicisi (G5.1). `parse` metni Discord markdown'ına göre
   düz bir ağaca çevirir, `render` ağaçtan DOM kurar. innerHTML kullanılmaz: yazılan her şey
   textContent / öznitelik olarak girer, bağlantılar yalnızca http(s). Node testi: scripts/test-discord.js. */
var AxDiscord = (function () {
  "use strict";
  var HEX = /^#[0-9a-f]{6}$/i;

  // Satır içi kurallar: metinde en önce eşleşen kazanır, aynı yerde eşleşenlerde listedeki sıra.
  var RULES = [
    [/```([\s\S]+?)```/, function (m) { return { t: "code", text: m[1] }; }],
    [/`([^`\n]+)`/, function (m) { return { t: "code", text: m[1] }; }],
    [/\|\|([\s\S]+?)\|\|/, function (m, ctx) { return { t: "spoiler", c: inline(m[1], ctx) }; }],
    [/\*\*([\s\S]+?)\*\*/, function (m, ctx) { return { t: "b", c: inline(m[1], ctx) }; }],
    [/__([\s\S]+?)__/, function (m, ctx) { return { t: "u", c: inline(m[1], ctx) }; }],
    [/\*([^*\s](?:[^*]*?[^*\s])?)\*/, function (m, ctx) { return { t: "i", c: inline(m[1], ctx) }; }],
    [/(?:^|(?<=[^\w]))_([^_\s](?:[^_]*?[^_\s])?)_(?![\w])/, function (m, ctx) { return { t: "i", c: inline(m[1], ctx) }; }],
    [/~~([\s\S]+?)~~/, function (m, ctx) { return { t: "s", c: inline(m[1], ctx) }; }],
    [/\[([^\]\n]+)\]\((https?:\/\/[^\s)]+)\)/, function (m, ctx) { return { t: "a", href: m[2], c: inline(m[1], ctx) }; }],
    [/<@&(\d+)>/, function (m, ctx) { return { t: "pill", text: "@" + name(ctx.roles, m[1], ctx.en ? "role" : "rol") }; }],
    [/<@!?(\d+)>/, function (m, ctx) { return { t: "pill", text: "@" + name(ctx.users, m[1], ctx.en ? "user" : "kullanıcı") }; }],
    [/<#(\d+)>/, function (m, ctx) { return { t: "pill", text: "#" + name(ctx.channels, m[1], ctx.en ? "channel" : "kanal") }; }],
    [/<(a?):(\w{2,32}):(\d+)>/, function (m) { return { t: "emoji", id: m[3], anim: m[1] === "a", text: ":" + m[2] + ":" }; }],
    [/<t:(-?\d{1,13})(?::[tTdDfFR])?>/, function (m, ctx) { return { t: "time", text: when(+m[1], ctx) }; }],
    [/\{(kullanıcı|kanal|rol)\}/, function (m, ctx) {
      var v = m[1] === "kullanıcı" ? "@" + (ctx.user || "kullanıcı") : m[1] === "kanal" ? "#" + (ctx.en ? "general" : "genel") : "@" + (ctx.en ? "Member" : "Üye");
      return { t: "pill", text: v };
    }],
    [/https?:\/\/[^\s<]*[^\s<.,:;"')\]]/, function (m) { return { t: "a", href: m[0], c: [m[0]] }; }]
  ];

  function name(map, id, fallback) { return (map && map[id]) || fallback; }
  function when(sec, ctx) {
    var d = new Date(sec * 1000);
    return isNaN(d) ? String(sec) : d.toLocaleString(ctx.en ? "en-GB" : "tr-TR", { dateStyle: "medium", timeStyle: "short" });
  }

  function inline(s, ctx) {
    var out = [];
    while (s) {
      var best = null;
      for (var i = 0; i < RULES.length; i++) {
        var m = RULES[i][0].exec(s);
        if (m && (!best || m.index < best.m.index)) best = { m: m, f: RULES[i][1] };
      }
      if (!best) { out.push(s); break; }
      if (best.m.index) out.push(s.slice(0, best.m.index));
      out.push(best.f(best.m, ctx));
      s = s.slice(best.m.index + best.m[0].length);
    }
    return out;
  }

  // Blok kuralları: kod bloğu, başlık (#, ##, ###), alt yazı (-#), alıntı (> ve >>>), madde / sıralı liste.
  function parse(src, ctx, nested) {
    ctx = ctx || {};
    var lines = String(src).replace(/\r\n?/g, "\n").split("\n"), out = [], para = null, i = 0, m;
    function flush() { para = null; }
    while (i < lines.length) {
      var l = lines[i];
      if ((m = /^```(\w*)$/.exec(l.trim())) || /^```[^`]*$/.test(l.trim())) {
        flush();
        var code = [], first = l.trim().slice(3);
        if (first && !m) code.push(first);
        i++;
        while (i < lines.length && lines[i].trim().indexOf("```") !== 0) code.push(lines[i++]);
        i++;
        out.push({ t: "pre", text: code.join("\n") });
        continue;
      }
      if (!nested && /^>>> /.test(l)) {
        flush();
        out.push({ t: "quote", c: parse([l.slice(4)].concat(lines.slice(i + 1)).join("\n"), ctx, true) });
        break;
      }
      if (!nested && /^> /.test(l)) {
        flush();
        var q = [];
        while (i < lines.length && /^> /.test(lines[i])) q.push(lines[i++].slice(2));
        out.push({ t: "quote", c: parse(q.join("\n"), ctx, true) });
        continue;
      }
      if ((m = /^(#{1,3}) (.+)$/.exec(l))) { flush(); out.push({ t: "h" + m[1].length, c: inline(m[2], ctx) }); i++; continue; }
      if ((m = /^-# (.+)$/.exec(l))) { flush(); out.push({ t: "sub", c: inline(m[1], ctx) }); i++; continue; }
      if (/^\s*[-*] .+/.test(l) || /^\s*\d{1,3}\. .+/.test(l)) {
        flush();
        var ordered = /^\s*\d/.test(l), items = [], re = ordered ? /^\s*(\d{1,3})\. (.+)$/ : /^\s*[-*] (.+)$/, start = 1;
        while (i < lines.length && (m = re.exec(lines[i]))) {
          if (ordered && !items.length) start = +m[1];
          items.push(inline(m[ordered ? 2 : 1], ctx));
          i++;
        }
        out.push(ordered ? { t: "ol", start: start, items: items } : { t: "ul", items: items });
        continue;
      }
      if (!para) { para = { t: "p", c: [] }; out.push(para); } else para.c.push("\n");
      para.c.push.apply(para.c, inline(l, ctx));
      i++;
    }
    return out;
  }

  /* ---- DOM ---- */
  function el(tag, cls, text) {
    var e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.textContent = text;
    return e;
  }
  var TAGS = { b: "strong", i: "em", u: "u", s: "s" };
  function inlineDom(parent, nodes) {
    nodes.forEach(function (n) {
      if (typeof n === "string") {
        n.split("\n").forEach(function (part, k) {
          if (k) parent.appendChild(document.createElement("br"));
          if (part) parent.appendChild(document.createTextNode(part));
        });
        return;
      }
      var e;
      if (TAGS[n.t]) { e = el(TAGS[n.t]); inlineDom(e, n.c); }
      else if (n.t === "code") e = el("code", null, n.text);
      else if (n.t === "spoiler") {
        e = el("span", "dspoiler");
        e.tabIndex = 0;
        e.setAttribute("role", "button");
        e.addEventListener("click", function () { e.classList.add("open"); });
        inlineDom(e, n.c);
      } else if (n.t === "a") {
        e = el("a", "dlink");
        e.href = n.href;
        e.target = "_blank";
        e.rel = "noopener noreferrer";
        inlineDom(e, n.c);
      } else if (n.t === "pill") e = el("span", "dmention", n.text);
      else if (n.t === "time") e = el("span", "dtimestamp", n.text);
      else if (n.t === "emoji") {
        e = el("img", "demoji");
        e.alt = n.text;
        e.title = n.text;
        e.src = "https://cdn.discordapp.com/emojis/" + n.id + "." + (n.anim ? "gif" : "webp") + "?size=44";
      }
      if (e) parent.appendChild(e);
    });
  }
  function blocksDom(parent, blocks) {
    blocks.forEach(function (b) {
      var e;
      if (b.t === "p") { e = el("div", "dp"); inlineDom(e, b.c); }
      else if (/^h[123]$/.test(b.t)) { e = el("div", "d" + b.t); inlineDom(e, b.c); }
      else if (b.t === "sub") { e = el("div", "dsub"); inlineDom(e, b.c); }
      else if (b.t === "pre") e = el("pre", "dpre", b.text);
      else if (b.t === "quote") { e = el("div", "dquote"); blocksDom(e, b.c); }
      else if (b.t === "ul" || b.t === "ol") {
        e = el(b.t, "dlist");
        if (b.t === "ol" && b.start !== 1) e.start = b.start;
        b.items.forEach(function (it) { var li = el("li"); inlineDom(li, it); e.appendChild(li); });
      }
      if (e) parent.appendChild(e);
    });
  }
  function md(parent, text, ctx) { blocksDom(parent, parse(text, ctx)); }

  var STYLES = { primary: 1, secondary: 1, success: 1, danger: 1, link: 1 };
  // Buton tanımı: "😀 Etiket:stil|Başka:danger"; stil yoksa secondary.
  function buttons(spec) {
    return String(spec || "").split("|").filter(function (s) { return s.trim(); }).map(function (s) {
      var k = s.lastIndexOf(":"), style = k > 0 ? s.slice(k + 1).trim() : "";
      return STYLES[style] ? { label: s.slice(0, k).trim(), style: style } : { label: s.trim(), style: "secondary" };
    });
  }

  function avatar(text, cls) { return el("span", cls || "dav", (text || "A").charAt(0).toUpperCase()); }

  /* model: { author, bot, time, dm, ephemeral, muted, content, embeds: [{ colour, author, title, description,
     fields: [{ name, value, inline }], thumb, image, footer }], components: [{ label, style }] } */
  /* `append`: hedef temizlenmeden sona eklenir (simülatör akışı). `model.system`: Discord'un gri sistem satırı
     ("rol verildi" gibi), `model.icon` başında. */
  function render(target, model, ctx, append) {
    ctx = ctx || {};
    if (!append) while (target.firstChild) target.removeChild(target.firstChild);
    if (model.system) {
      var sys = el("div", "dsys" + (model.muted ? " dmuted" : ""));
      sys.appendChild(el("span", "dsysi", model.icon || "•"));
      var st = el("span"); inlineDom(st, inline(model.system, ctx)); sys.appendChild(st);
      target.appendChild(sys);
      return;
    }
    if (model.dm) {
      var head = el("div", "ddm");
      head.append(el("span", "ddmi", "✉"), document.createTextNode(ctx.en ? " Direct message from " + model.author : " " + model.author + " — özel mesaj"));
      target.appendChild(head);
    }
    var msg = el("div", "dmsg" + (model.muted ? " dmuted" : ""));
    msg.appendChild(avatar(model.author));
    var body = el("div", "dbody");
    var name = el("div", "dname");
    name.append(el("span", null, model.author || "AxBot"));
    if (model.bot !== false) name.append(el("span", "dbot", ctx.en ? "APP" : "UYGULAMA"));
    name.append(el("span", "dtime", model.time || (ctx.en ? "Today" : "Bugün")));
    body.appendChild(name);
    if (model.content) { var c = el("div", "dtext"); md(c, model.content, ctx); body.appendChild(c); }
    (model.embeds || []).forEach(function (em) {
      var box = el("div", "dembed");
      if (HEX.test(em.colour || "")) box.style.borderLeftColor = em.colour;
      var main = el("div", "demain");
      if (em.author) main.appendChild(el("div", "deauthor", em.author));
      if (em.title) { var t = el("div", "detitle"); inlineDom(t, inline(em.title, ctx)); main.appendChild(t); }
      if (em.description) { var d = el("div", "dedesc"); md(d, em.description, ctx); main.appendChild(d); }
      if (em.fields && em.fields.length) {
        var fs = el("div", "defields");
        em.fields.forEach(function (f) {
          var fe = el("div", "defield" + (f.inline ? " inl" : ""));
          var fn = el("div", "defname"); inlineDom(fn, inline(f.name, ctx));
          var fv = el("div", "defvalue"); md(fv, f.value, ctx);
          fe.append(fn, fv);
          fs.appendChild(fe);
        });
        main.appendChild(fs);
      }
      if (em.image) main.appendChild(el("div", "deimage", ctx.en ? "image" : "görsel"));
      if (em.footer) { var ft = el("div", "defooter"); inlineDom(ft, inline(em.footer, ctx)); main.appendChild(ft); }
      box.appendChild(main);
      if (em.thumb) box.appendChild(avatar(em.thumb, "dethumb"));
      body.appendChild(box);
    });
    if (model.poll) {
      var p = model.poll, pb = el("div", "dpoll");
      var pq = el("div", "dpollq"); inlineDom(pq, inline(p.question || "", ctx)); pb.appendChild(pq);
      pb.appendChild(el("div", "dpollh", p.multi ? (ctx.en ? "Select one or more answers" : "Bir ya da daha fazla cevap seç") : (ctx.en ? "Select one answer" : "Bir cevap seç")));
      (p.answers || []).forEach(function (a) { pb.appendChild(el("div", "dpolla", a)); });
      pb.appendChild(el("div", "dpollf", (ctx.en ? "0 votes · " + p.hours + "h left" : "0 oy · " + p.hours + " sa kaldı")));
      body.appendChild(pb);
    }
    if (model.components && model.components.length) {
      var row = el("div", "dcomps");
      model.components.forEach(function (b) { row.appendChild(el("span", "dbtn " + b.style, b.label + (b.style === "link" ? " ↗" : ""))); });
      body.appendChild(row);
    }
    if (model.ephemeral) body.appendChild(el("div", "deph", ctx.en ? "👁 Only you can see this" : "👁 Bunu yalnızca sen görebilirsin"));
    msg.appendChild(body);
    target.appendChild(msg);
  }

  /* Simülatör oynatıcısı: adımlar sırayla eklenir. Adım bir mesaj modelidir (render) ya da
     `{ skip: "2 saat" }` (zaman atlama: beklemeden sonraki adıma geçilir, gri satır olarak yazılır).
     Denetimler: oynat / duraklat, tek adım, hız (1x, 2x, 4x), baştan. Döner: { stop }. */
  function play(target, steps, ctx, opts) {
    ctx = ctx || {};
    opts = opts || {};
    var en = ctx.en, i = 0, timer = null, speed = 1, BASE = opts.delay || 900;
    while (target.firstChild) target.removeChild(target.firstChild);
    var bar = el("div", "dplay");
    var feed = el("div", "dview dsim");
    function btn(text, label, fn) {
      var b = el("button", "dpb", text);
      b.type = "button";
      b.title = label;
      b.setAttribute("aria-label", label);
      b.addEventListener("click", fn);
      bar.appendChild(b);
      return b;
    }
    var toggle = btn("⏸", en ? "Pause" : "Duraklat", function () { timer ? pause() : run(); });
    btn("⏭", en ? "Next step" : "Sonraki adım", function () { pause(); next(); });
    var rate = btn("1x", en ? "Speed" : "Hız", function () { speed = speed === 4 ? 1 : speed * 2; rate.textContent = speed + "x"; });
    btn("↺", en ? "Restart" : "Baştan", function () { pause(); i = 0; while (feed.firstChild) feed.removeChild(feed.firstChild); count(); run(); });
    var pos = el("span", "dpos");
    bar.appendChild(pos);
    target.append(bar, feed);
    function count() { pos.textContent = i + " / " + steps.length; }
    function next() {
      if (i >= steps.length) { pause(); return false; }
      var s = steps[i++];
      if (s.skip) render(feed, { system: (en ? "Time skipped: " : "Zaman atlandı: ") + s.skip, icon: "⏩", muted: true }, ctx, true);
      else render(feed, s, ctx, true);
      if (feed.lastChild && feed.lastChild.scrollIntoView && opts.follow) feed.lastChild.scrollIntoView({ block: "nearest" });
      count();
      return true;
    }
    function pause() { clearTimeout(timer); timer = null; toggle.textContent = "▶"; toggle.title = en ? "Play" : "Oynat"; }
    function run() {
      if (i >= steps.length) { i = 0; while (feed.firstChild) feed.removeChild(feed.firstChild); }
      toggle.textContent = "⏸"; toggle.title = en ? "Pause" : "Duraklat";
      (function tick() { timer = next() ? setTimeout(tick, BASE / speed) : null; if (!timer) pause(); })();
    }
    count();
    if (opts.paused) pause(); else run();
    return { stop: pause };
  }

  return { parse: parse, inline: inline, buttons: buttons, render: render, play: play };
})();
if (typeof module !== "undefined") module.exports = AxDiscord;
