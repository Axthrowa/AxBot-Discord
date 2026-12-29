// Panel kabuğu: kenar çubuğu (katlanır alanlar, dar ekranda çekmece), Ctrl+K komut paleti, dil seçimi.
// Satır içi betik yasak (CSP), bu yüzden her şey burada olay dinleyicisiyle bağlanır.
(function () {
  var shell = document.querySelector(".shell");
  var en = document.documentElement.lang === "en";
  var text = en
    ? { search: "Search modules and pages…", none: "No results", dialog: "Command palette" }
    : { search: "Modül ya da sayfa ara…", none: "Sonuç yok", dialog: "Komut paleti" };

  // ---- Katlanır alanlar: kapatılanlar tarayıcıda saklanır; açık sayfanın alanı her zaman açık.
  var closedKey = "axbot-kapali-alanlar";
  var closed = [];
  try { closed = JSON.parse(localStorage.getItem(closedKey) || "[]"); } catch (e) { closed = []; }
  document.querySelectorAll(".side details.sgrp").forEach(function (group) {
    var area = group.getAttribute("data-area");
    if (closed.indexOf(area) >= 0 && !group.querySelector(".li.on")) group.open = false;
    group.addEventListener("toggle", function () {
      closed = closed.filter(function (a) { return a !== area; });
      if (!group.open) closed.push(area);
      try { localStorage.setItem(closedKey, JSON.stringify(closed)); } catch (e) {}
    });
  });
  var current = document.querySelector(".side .li.on");
  if (current) current.scrollIntoView({ block: "nearest" });

  // ---- Dar ekranda kenar çubuğu çekmece: menü düğmesi açar, dışarıya basınca ya da Esc ile kapanır.
  var toggle = document.querySelector("[data-side]");
  function setSide(open) {
    if (!shell) return;
    shell.classList.toggle("sideopen", open);
    if (toggle) toggle.setAttribute("aria-expanded", open ? "true" : "false");
  }
  if (toggle) toggle.addEventListener("click", function (e) { e.stopPropagation(); setSide(!shell.classList.contains("sideopen")); });
  document.addEventListener("click", function (e) {
    if (shell && shell.classList.contains("sideopen") && !e.target.closest(".side")) setSide(false);
  });
  document.addEventListener("keydown", function (e) { if (e.key === "Escape") setSide(false); });

  // ---- Geri alınamayan formlar (`data-confirm`) göndermeden önce sorar.
  document.addEventListener("submit", function (e) {
    var question = e.target.getAttribute("data-confirm");
    if (question && !confirm(question)) e.preventDefault();
  });

  // ---- Dil seçimi.
  document.querySelectorAll("[data-lang]").forEach(function (link) {
    link.addEventListener("click", function (e) {
      e.preventDefault();
      document.cookie = "lang=" + link.getAttribute("data-lang") + ";path=/;max-age=31536000;SameSite=Lax";
      location.reload();
    });
  });

  // ---- Komut paleti: sayfadaki bütün gezinme bağlantılarında arar.
  var items = [];
  var seen = {};
  document.querySelectorAll(".side .snav a[href], .top .pop a[href]").forEach(function (a) {
    var href = a.getAttribute("href");
    var count = a.querySelector(".linum");
    var label = (a.getAttribute("title") || a.textContent || "").trim();
    if (count && count.textContent) label = label.slice(0, -count.textContent.length);
    if (!label || href === "#" || seen[href + label]) return;
    seen[href + label] = true;
    var group = a.closest(".sgrp");
    var area = group && group.querySelector(".lt span");
    items.push({ href: href, label: label, hint: area ? area.textContent : "", keys: a.getAttribute("data-k") || "" });
  });
  // Bu sayfanın ayarları (alan ve bölüm adları): seçilince sekmesi açılır, alana gidilir.
  var here = en ? "This page" : "Bu sayfa";
  document.querySelectorAll("main label.field > span, main label.check, main .sect > h3, main .sect > summary > h3").forEach(function (node) {
    var label = node.textContent.trim().slice(0, 80);
    var target = node.closest("label") || node.closest(".sect");
    if (!label || !target || seen["#" + label]) return;
    seen["#" + label] = true;
    items.push({ el: target, label: label, hint: here, keys: "" });
  });
  function go(it) {
    if (!it.el) { location.href = it.href; return; }
    close();
    it.el.dispatchEvent(new CustomEvent("ax:reveal", { bubbles: true }));
    var fold = it.el.closest("details");
    if (fold) fold.open = true;
    it.el.scrollIntoView({ block: "center" });
    var control = it.el.querySelector("input:not([type=hidden]), select, textarea");
    if (control) control.focus({ preventScroll: true });
  }

  // Katlı bölümdeki hatalı alan: tarayıcı gösterebilsin diye bölüm açılır.
  document.addEventListener("invalid", function (e) {
    var fold = e.target.closest && e.target.closest("details");
    if (fold) fold.open = true;
  }, true);

  var overlay = document.createElement("div");
  overlay.className = "palette";
  overlay.hidden = true;
  overlay.innerHTML = '<div class="pbox" role="dialog"><input type="text"><ul role="listbox"></ul></div>';
  overlay.querySelector(".pbox").setAttribute("aria-label", text.dialog);
  overlay.querySelector("input").setAttribute("placeholder", text.search);
  overlay.querySelector("input").setAttribute("aria-label", text.search);
  document.body.appendChild(overlay);
  var input = overlay.querySelector("input");
  var list = overlay.querySelector("ul");
  var shown = [];
  var cursor = 0;

  function fold(text) {
    return text.toLocaleLowerCase("tr").replace(/ı/g, "i").replace(/ğ/g, "g").replace(/ü/g, "u").replace(/ş/g, "s").replace(/ö/g, "o").replace(/ç/g, "c");
  }
  function render() {
    var q = fold(input.value.trim());
    shown = items.filter(function (it) { return !q || fold(it.label + " " + it.hint + " " + it.keys).indexOf(q) >= 0; }).slice(0, 12);
    cursor = Math.min(cursor, Math.max(shown.length - 1, 0));
    list.innerHTML = "";
    if (!shown.length) {
      var empty = document.createElement("li");
      empty.className = "empty";
      empty.textContent = text.none;
      list.appendChild(empty);
      return;
    }
    shown.forEach(function (it, i) {
      var li = document.createElement("li");
      li.setAttribute("role", "option");
      li.className = i === cursor ? "on" : "";
      li.textContent = it.label;
      if (it.hint) {
        var small = document.createElement("small");
        small.textContent = it.hint;
        li.appendChild(small);
      }
      li.addEventListener("mousedown", function (e) { e.preventDefault(); go(it); });
      list.appendChild(li);
    });
  }
  function open() {
    overlay.hidden = false;
    input.value = "";
    cursor = 0;
    render();
    input.focus();
  }
  function close() { overlay.hidden = true; }

  document.addEventListener("keydown", function (e) {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") { e.preventDefault(); overlay.hidden ? open() : close(); }
    else if (e.key === "Escape" && !overlay.hidden) close();
  });
  input.addEventListener("input", function () { cursor = 0; render(); });
  input.addEventListener("keydown", function (e) {
    if (e.key === "ArrowDown") { e.preventDefault(); cursor = Math.min(cursor + 1, shown.length - 1); render(); }
    else if (e.key === "ArrowUp") { e.preventDefault(); cursor = Math.max(cursor - 1, 0); render(); }
    else if (e.key === "Enter" && shown[cursor]) { e.preventDefault(); go(shown[cursor]); }
  });
  overlay.addEventListener("mousedown", function (e) { if (e.target === overlay) close(); });
  document.querySelectorAll("[data-palette]").forEach(function (b) { b.addEventListener("click", open); });
})();

// Kaydedilmemiş değişiklikler: `.savebar` içeren her form izlenir. Değişen alan sayısı
// kaydet çubuğunda ve üst çubukta görünür; "Geri al" formu ilk hâline döndürür,
// kaydetmeden sayfadan çıkarken tarayıcı uyarır. `data-yerinde` formlar arka planda kaydedilir:
// sunucunun döndürdüğü sayfa ekrandakiyle aynıysa sayfa yenilenmez, liste değiştiyse aynı yerden yenilenir.
// `data-yerinde="tek"`: ayar değil tek seferlik iş (davet oluşturma); sonuç çubukta gösterilir, form olduğu gibi kalır.
(function () {
  var en = document.documentElement.lang === "en";
  var badge = document.querySelector("[data-dirty]");
  var forms = Array.prototype.filter.call(document.querySelectorAll("form"), function (f) { return f.querySelector(".savebar"); });
  if (!forms.length) return;
  var submitting = false;

  function snapshot(form) {
    var out = {};
    new FormData(form).forEach(function (v, k) {
      if (k === "csrf" || typeof v !== "string") return;
      (out[k] = out[k] || []).push(v);
    });
    return out;
  }
  // Alanların dizilişi: listeye öğe eklenip silindiyse (işaretsiz "sil" kutusu dahil) değişir.
  function shape(form) {
    return Array.prototype.map.call(form.querySelectorAll("[name]"), function (f) {
      return f.name + (f.type === "checkbox" || f.type === "radio" ? "=" + f.value : "");
    }).join("\u0000");
  }
  function changed(a, b) {
    var n = 0, seen = {};
    Object.keys(a).concat(Object.keys(b)).forEach(function (k) {
      if (seen[k]) return;
      seen[k] = true;
      if ((a[k] || []).join("\u0000") !== (b[k] || []).join("\u0000")) n++;
    });
    return n;
  }
  // Sayfa açıkken başka bir yöneticinin ya da komutun değiştirdiği alanlar. Formun tamamı gönderildiği için
  // birleştirilmezse eski değerleri geri yazılırdı. `take`: benim dokunmadıklarım (ve kutu listeleri); `clash`: ikimizin de değiştirdiği.
  // shortcut: okuma ile kayıt arasındaki saniyenin altındaki boşluk korunmaz; gerekirse sunucuda sürüm denetimi.
  function merge(page, start, mine, fresh) {
    var out = { take: {}, clash: [] };
    var same = function (a, b) { return a.join("\u0000") === b.join("\u0000"); };
    Object.keys(Object.assign({}, start, mine, fresh)).forEach(function (k) {
      var was = start[k] || [], my = mine[k] || [], now = fresh[k] || [];
      if (same(was, now) || same(my, now)) return;
      var field = Array.prototype.find.call(page.elements, function (f) { return f.name === k; });
      if (!field) return; // tarayıcıda eklenen alan
      if (field.type === "checkbox" || field.multiple) {
        out.take[k] = now.filter(function (v) { return my.includes(v) || !was.includes(v); })
          .concat(my.filter(function (v) { return !was.includes(v) && !now.includes(v); }));
      } else if (same(was, my)) out.take[k] = now;
      else out.clash.push(k);
    });
    return out;
  }
  function label(n) {
    return en ? n + (n === 1 ? " unsaved change" : " unsaved changes") : n + " kaydedilmemiş değişiklik";
  }
  function total() {
    return forms.reduce(function (sum, f) { return sum + (f._dirty || 0); }, 0);
  }
  function refresh() {
    var n = total();
    if (badge) { badge.hidden = !n; badge.textContent = "● " + label(n); }
  }

  var scrollKey = "axbot-kaydirma";
  function leave(url) {
    submitting = true;
    try { sessionStorage.setItem(scrollKey, String(window.scrollY)); } catch (e) {}
    location.replace(url + location.hash);
  }
  // Sunucunun `alan` ile bildirdiği hatalı alan: açıklama altına yazılır, gizli sekmedeyse sekmesi açılır.
  function unpin() {
    document.querySelectorAll(".fielderr").forEach(function (n) { n.remove(); });
    document.querySelectorAll("[aria-errormessage]").forEach(function (n) {
      n.removeAttribute("aria-errormessage"); n.removeAttribute("aria-invalid");
    });
  }
  function pin(form, name, text) {
    unpin();
    var field = name && Array.prototype.find.call(form.elements, function (f) { return f.name === name && f.type !== "hidden"; });
    if (!field) return false;
    var box = field.closest(".checks") || field.closest("label") || field;
    // Aramalı seçicide görünen kutu, gizlenen `select`in yanındadır.
    var control = field.hidden ? box.querySelector(".cbx-in") || field : field;
    var note = document.createElement("small");
    note.className = "fielderr";
    note.id = "alan-hatasi";
    note.textContent = text;
    if (box.matches("label.field")) box.appendChild(note); else box.after(note);
    control.setAttribute("aria-invalid", "true");
    control.setAttribute("aria-errormessage", note.id);
    field.addEventListener("input", unpin, { once: true });
    field.addEventListener("change", unpin, { once: true });
    field.dispatchEvent(new CustomEvent("ax:reveal", { bubbles: true }));
    var fold = field.closest("details");
    if (fold) fold.open = true;
    box.scrollIntoView({ block: "center" });
    // Seçiciye odaklanmak listesini açar ve açıklamayı örter.
    if (control === field) field.focus({ preventScroll: true });
    return true;
  }
  // `durum` adresten silinir: yenileyince eski "Kaydedildi" çıkmasın, aynı adrese dönüş gerçekten yüklensin.
  var here = new URL(location.href);
  var wrong = here.searchParams.get("alan");
  if (here.searchParams.has("durum")) {
    here.searchParams.delete("durum");
    here.searchParams.delete("alan");
    history.replaceState(null, "", here.pathname + here.search + here.hash);
  }
  var scroll = null;
  try { scroll = sessionStorage.getItem(scrollKey); sessionStorage.removeItem(scrollKey); } catch (e) {}
  if (scroll !== null) window.addEventListener("load", function () { window.scrollTo(0, Number(scroll)); });

  forms.forEach(function (form) {
    var bar = form.querySelector(".savebar");
    var info = document.createElement("span");
    info.className = "sbinfo";
    info.setAttribute("role", "status");
    var undo = document.createElement("button");
    undo.type = "button";
    undo.className = "ghost";
    undo.textContent = en ? "Undo" : "Geri al";
    undo.hidden = true;
    bar.appendChild(undo);
    bar.appendChild(info);
    var start = snapshot(form);
    var layout = shape(form);
    function say(text, kind) {
      info.textContent = text;
      info.className = "sbinfo" + (kind ? " " + kind : "");
    }
    function update() {
      form._dirty = changed(start, snapshot(form));
      bar.classList.toggle("on", form._dirty > 0);
      // Discord'a yayın yapan formlarda (gömülü mesaj, rol menüsü) "taslak" etiketi.
      form.querySelectorAll("[data-draft]").forEach(function (d) { d.hidden = !form._dirty; });
      undo.hidden = !form._dirty;
      say(form._dirty ? label(form._dirty) : "");
      refresh();
    }
    form.addEventListener("input", update);
    form.addEventListener("change", update);
    undo.addEventListener("click", function () {
      // Başkasının yazdığı görünsün. `durum` adresi değiştirir: aynı adrese (#sekme) dönüş sayfayı yüklemezdi.
      if (form._stale) return leave(location.pathname + (location.search ? location.search + "&" : "?") + "durum=yenile");
      form.reset(); update();
    });
    var flash = document.querySelector(".flash");
    if (scroll !== null && flash) say(flash.textContent, flash.classList.contains("ok") ? "ok" : "err");
    // Sekmeler ve seçiciler kurulduktan sonra.
    if (wrong && flash) window.addEventListener("load", function () { pin(form, wrong, flash.textContent); });

    form.addEventListener("submit", function (e) {
      var by = e.submitter;
      // Kendi adresi ya da değeri olan düğmeler (doğrulama sihirbazı) olağan yolla gider; `data-yerinde` düğmeler hariç.
      if (!form.hasAttribute("data-yerinde") || (by && !by.hasAttribute("data-yerinde") && (by.name || by.hasAttribute("formaction")))) { submitting = true; return; }
      e.preventDefault();
      var sent = snapshot(form), body = new URLSearchParams(new FormData(form)), focused = document.activeElement;
      var once = form.dataset.yerinde === "tek", extra = by && by.name;
      if (extra) body.append(by.name, by.value);
      form.inert = true; // yanıt gelene kadar ikinci gönderim ve düzenleme olmasın
      say(en ? "Saving…" : "Kaydediliyor…");
      var read = function (res) { return res.text().then(function (html) { return { res: res, page: new DOMParser().parseFromString(html, "text/html") }; }); };
      var seen = start, rows = layout, clash = null;
      (once ? Promise.resolve() : fetch(location.pathname + location.search, { credentials: "same-origin", cache: "no-store" }).then(read).then(function (r) {
        var current = r.page.querySelector("form[data-yerinde]");
        if (!r.res.ok || !current) throw r.res.status;
        seen = snapshot(current);
        rows = shape(current);
        var both = merge(current, start, sent, seen);
        if (both.clash.length) {
          clash = both.clash;
          clash.forEach(function (k) { start[k] = seen[k] || []; }); // yeniden kaydedince benimki geçerli olur
          form._stale = true;
          return;
        }
        Object.keys(both.take).forEach(function (k) {
          body.delete(k);
          both.take[k].forEach(function (v) { body.append(k, v); });
        });
      }))
        .then(function () { return clash ? null : fetch(form.action, { method: "POST", body: body, credentials: "same-origin" }).then(read); })
        .then(function (r) {
          if (!r) {
            form.inert = false;
            var why = en
              ? "⚠️ Not saved: someone else changed this while you were editing. Press Save again to keep yours, or Undo to see theirs."
              : "⚠️ Kaydedilmedi: sen düzenlerken burayı başka biri de değiştirdi. Seninki kalsın diyorsan tekrar Kaydet'e, onunkini görmek için Geri al'a bas.";
            pin(form, clash[0], why);
            say(why, "err");
            return;
          }
          var page = r.page;
          var fresh = page.querySelector("form[data-yerinde]"), result = page.querySelector(".flash");
          if (!r.res.ok || !fresh || !result) throw r.res.status;
          var ok = result.classList.contains("ok");
          // Hata olsa da bir şey yazılmış olabilir (deneme mesajı gitmedi ama zamanlayıcı eklendi): o zaman da yenile.
          if (!once && ((ok && extra) || shape(fresh) !== (ok ? layout : rows) || changed(ok ? sent : seen, snapshot(fresh)))) return leave(r.res.url);
          form.inert = false;
          var old = document.querySelector(".flash");
          if (old) old.remove();
          unpin();
          if (ok) {
            // "Geri al" artık kaydedilen hâle döner.
            Array.prototype.forEach.call(form.elements, function (f) {
              if (f.type === "checkbox" || f.type === "radio") f.defaultChecked = f.checked;
              else if (f.tagName === "SELECT") Array.prototype.forEach.call(f.options, function (o) { o.defaultSelected = o.selected; });
              else if ("defaultValue" in f) f.defaultValue = f.value;
            });
            start = sent;
            form._stale = false;
            var title = document.querySelector(".mtitle h1"), now = page.querySelector(".mtitle h1");
            if (title && now) title.replaceWith(document.importNode(now, true)); // AÇIK / KAPALI rozeti
            update();
          }
          say(result.textContent, ok ? "ok" : "err");
          if (once && ok) info.replaceChildren.apply(info, Array.from(document.importNode(result, true).childNodes)); // bağlantı tıklanabilsin
          var pinned = !ok && pin(form, new URL(r.res.url).searchParams.get("alan"), result.textContent);
          if (focused && !pinned) focused.focus({ preventScroll: true });
        })
        .catch(function (status) {
          form.inert = false;
          say(status === 401
            ? (en ? "❌ Not saved: you are signed out. Type /panel in Discord to sign in again." : "❌ Kaydedilmedi: oturumun kapanmış. Discord'da /panel yazıp yeniden giriş yap.")
            : (en ? "❌ Could not save. Your edits are still here; try again." : "❌ Kaydedilemedi. Yazdıkların duruyor; tekrar dene."), "err");
          if (focused) focused.focus({ preventScroll: true });
        });
    });
  });

  window.addEventListener("beforeunload", function (e) {
    if (submitting || !total()) return;
    e.preventDefault();
    e.returnValue = "";
  });
})();

/* Eklenti kartı anahtarı: sayfayı yenilemeden (kaydırma yerinde kalsın) kaydeder; hata olursa normal gönderim. */
(function () {
  const en = document.documentElement.lang === "en";
  document.querySelectorAll("form.swf").forEach(function (form) {
    form.addEventListener("submit", function (e) {
      e.preventDefault();
      const btn = form.querySelector("button.sw");
      const next = form.querySelector('input[name="acik"]');
      if (!btn || !next || btn.disabled) return;
      btn.disabled = true;
      fetch(form.action, { method: "POST", body: new URLSearchParams(new FormData(form)), credentials: "same-origin" })
        .then(function (res) {
          if (!res.ok || res.url.indexOf("durum=kaydedildi") < 0) throw new Error("kaydedilemedi");
          const on = next.value === "1";
          next.value = on ? "0" : "1";
          btn.classList.toggle("on", on);
          btn.setAttribute("aria-checked", String(on));
          const title = on ? (en ? "Turn commands off" : "Komutları kapat") : (en ? "Turn commands on" : "Komutları aç");
          btn.title = title;
          btn.setAttribute("aria-label", title);
          const card = form.closest(".pcard");
          if (card) card.classList.toggle("moff", !on);
          btn.disabled = false;
        })
        .catch(function () { form.submit(); });
    });
  });
})();

/* Modül sayfası sekmeleri: çubuk yalnızca JS varken görünür; seçili sekme adreste (#sekme-N) kalır.
   Dar ekranda sağdaki Discord önizlemesi ayrı bir "Önizleme" sekmesi olur. */
(function () {
  var bar = document.querySelector(".tabs[role=tablist]");
  var prev = document.getElementById("onizleme");
  if (!bar && !prev) return;
  var en = document.documentElement.lang === "en";
  if (!bar) {
    // Tek bölümlü sayfa: çubuk yalnızca dar ekrandaki önizleme sekmesi için kurulur.
    var form = document.querySelector(".mform");
    if (!form) return;
    bar = document.createElement("div");
    bar.className = "tabs only-narrow"; bar.setAttribute("role", "tablist");
    var first = document.createElement("button");
    first.type = "button"; first.setAttribute("role", "tab"); first.id = "sekme-0"; first.setAttribute("aria-controls", "bolum-0");
    first.textContent = en ? "Settings" : "Ayarlar";
    var whole = document.createElement("div"); whole.id = "bolum-0";
    form.parentNode.insertBefore(bar, form);
    form.parentNode.insertBefore(whole, form);
    whole.appendChild(form);
    bar.appendChild(first);
  }
  var tabs = Array.prototype.slice.call(bar.querySelectorAll("[role=tab]"));
  var panels = tabs.map(function (t) { return document.getElementById(t.getAttribute("aria-controls")); });
  if (prev) {
    var pt = document.createElement("button");
    pt.type = "button"; pt.setAttribute("role", "tab"); pt.className = "tab-narrow"; pt.id = "sekme-onizleme";
    pt.setAttribute("aria-controls", "onizleme"); pt.textContent = en ? "Preview" : "Önizleme";
    bar.appendChild(pt); tabs.push(pt); panels.push(null);
  }
  function show(i, focus) {
    var preview = tabs[i].id === "sekme-onizleme";
    tabs.forEach(function (t, j) {
      var on = i === j;
      t.setAttribute("aria-selected", String(on));
      t.tabIndex = on ? 0 : -1;
      if (panels[j]) panels[j].hidden = !on;
    });
    if (prev) prev.classList.toggle("on", preview);
    if (focus) tabs[i].focus();
    // Adres #sekmeN: bir öğenin kimliğiyle aynı olursa tarayıcı Tab gezinmesini oradan başlatır (içeriğe geç bağlantısı atlanır).
    if (!preview) history.replaceState(null, "", "#sekme" + i);
    if (panels[i]) panels[i].dispatchEvent(new CustomEvent("ax:sekme", { bubbles: true }));
  }
  function visible() { return tabs.filter(function (t) { return t.offsetParent !== null; }); }
  tabs.forEach(function (t, i) {
    t.addEventListener("click", function () { show(i, false); });
    t.addEventListener("keydown", function (e) {
      var v = visible(), at = v.indexOf(t), next = null;
      if (e.key === "ArrowRight") next = v[(at + 1) % v.length];
      else if (e.key === "ArrowLeft") next = v[(at - 1 + v.length) % v.length];
      else if (e.key === "Home") next = v[0];
      else if (e.key === "End") next = v[v.length - 1];
      if (next) { e.preventDefault(); show(tabs.indexOf(next), true); }
    });
  });
  // Geçersiz alan gizli sekmedeyse tarayıcı onu gösteremez ve form sessizce gönderilmez: o sekmeye geç.
  // Ctrl+K paleti de gizli sekmedeki bir ayara gidince (`ax:reveal`) aynısı.
  ["invalid", "ax:reveal"].forEach(function (type) {
    document.addEventListener(type, function (e) {
      panels.forEach(function (p, j) { if (p && p.hidden && p.contains(e.target)) show(j, false); });
    }, true);
  });
  // Geniş ekrana dönülünce önizleme sekmesi kaybolur: ilk sekmeye dön.
  window.addEventListener("resize", function () {
    if (prev && prev.classList.contains("on") && tabs[tabs.length - 1].offsetParent === null) show(0, false);
  });
  var start = tabs.findIndex(function (t, i) { return location.hash === "#sekme" + i || location.hash === "#" + t.id; });
  // Kaydedince aynı sekmeye dönülsün: yönlendirme, gönderilen adresin #parçasını korur.
  var owner = panels[0] && panels[0].closest("form");
  if (owner) owner.addEventListener("submit", function () { owner.action = owner.action.split("#")[0] + location.hash; });
  bar.hidden = false;
  show(start > 0 ? start : 0, false);
})();

/* Mesaj oluşturucu: değişken düğmeleri imlecin olduğu yere ekler; sağdaki önizleme son seçilen kutuyu
   botun gerçekte göndereceği biçimde (düz metin / embed / DM, butonlar) örnek değerlerle çizer (AxDiscord).
   Biçim metin kutusunun `data-pv-*` özniteliklerinden okunur (bkz. plugins.rs `Preview`). */
(function () {
  var box = document.getElementById("onizleme");
  if (!box || typeof AxDiscord === "undefined") return;
  var en = document.documentElement.lang === "en";
  var out = box.querySelector("[data-prev]"), note = box.querySelector("[data-prev-note]");
  // Açık sekmedeki ilk mesaj; hiçbiri görünmüyorsa sayfadaki ilk mesaj.
  function firstIn(root) { return Array.prototype.find.call(root.querySelectorAll("textarea[data-msg]"), function (t) { return t.offsetParent !== null; }); }
  var current = firstIn(document) || document.querySelector("textarea[data-msg]");
  var user = box.dataset.user || "", guild = box.dataset.guild || "", members = box.dataset.members || "0";
  var bot = box.dataset.bot || "AxBot";
  var ctx = { en: en, user: user };
  // {kullanıcı}, {kanal}, {rol} çizici tarafından hap olarak gösterilir; burada yalnız düz değerler.
  var sample = {
    "{isim}": user, "{sunucu}": guild, "{üye}": members, "{üye_sayısı}": members, "{seviye}": "5", "{yaş}": "20", "{sayı}": "3",
    "{mesaj}": en ? "hello" : "merhaba", "{kimlik}": "123456789012345678",
    "{argümanlar}": en ? "hello world" : "merhaba dünya", "{başlık}": en ? "Sample headline" : "Örnek başlık",
    "{bağlantı}": "https://example.com/haber", "{kaynak}": "RSS"
  };
  // Yalnızca karşılama / veda metinleri `|` ile birden çok metne bölünür (bkz. greetings).
  var SPLIT = ["welcome_message", "goodbye_message"];
  function fill(s) {
    Object.keys(sample).forEach(function (k) { s = s.split(k).join(sample[k]); });
    return s;
  }
  // Formun tamamından kurulan önizlemeler (plugins.rs `form_preview`): model alanlardan okunur.
  var marker = document.querySelector("[data-pv-form]"), formKind = marker && marker.dataset.pvForm;
  var form = marker && marker.closest("form");
  function val(name) {
    var e = form && form.elements[name];
    if (!e) return "";
    return e.type === "checkbox" ? e.checked : String(e.value || "").trim();
  }
  // Seçilen <option>'ın görünen adı (rol adı gibi); boş seçimde "".
  function label(name) {
    var e = form && form.elements[name];
    return e && e.value && e.selectedOptions && e.selectedOptions[0] ? e.selectedOptions[0].textContent.replace(/^@\s*/, "") : "";
  }
  var FORMS = {
    "karsilama-kanali": function () {
      var titles = { karsilama: "👋 " + (en ? "Welcome!" : "Hoş geldin!"), kurallar: "📜 " + (en ? "Server rules" : "Sunucu kuralları"),
        yetkililer: "🛡️ " + (en ? "Staff team" : "Yetkili ekibi"), baglantilar: "🔗 " + (en ? "Our links" : "Bağlantılarımız"),
        davet: "✉️ " + (en ? "Invite your friends" : "Arkadaşlarını davet et"), serbest: "" };
      var multi = [];
      for (var i = 0; i < 6; i++) {
        var kind = val("wc_kind_" + i);
        if (!kind) continue;
        var text = val("wc_text_" + i).split("{sunucu}").join(guild), buttons = [];
        if (kind === "baglantilar") {
          text = text.split("\n").filter(function (line) {
            var m = line.match(/^(.+?)\s*\|\s*(https:\/\/\S+)\s*$/);
            if (m && buttons.length < 5) buttons.push({ label: m[1], style: "link" });
            return !m;
          }).join("\n");
        }
        if (kind === "yetkililer" && label("wc_role_" + i)) text += (text ? "\n\n" : "") + "• {kullanıcı}\n• {kullanıcı}";
        if (kind === "davet") { text += (text ? "\n\n" : "") + "https://discord.gg/…"; buttons.push({ label: "✉ " + (en ? "Invite link" : "Davet bağlantısı"), style: "link" }); }
        multi.push({ embeds: [{ colour: box.dataset.colour, title: val("wc_title_" + i) || titles[kind] || "", description: text, image: !!val("wc_image_" + i) }], components: buttons });
      }
      return multi.length ? { multi: multi } : { muted: true, content: en ? "Add an item." : "Bir öğe ekle." };
    },
    anket: function () {
      var answers = val("poll_answers").split("\n").map(function (a) { return a.trim(); }).filter(Boolean).slice(0, 10);
      return { poll: { question: val("poll_question") || (en ? "Your question" : "Sorun"), answers: answers.length ? answers : ["…"], multi: val("poll_multi"), hours: val("poll_hours") || "24" } };
    },
    cekilis: function () {
      var mult = { minutes: 60, hours: 3600, days: 86400 }[val("gw_unit")] || 3600;
      var ends = Math.floor(Date.now() / 1000) + (parseInt(val("gw_every"), 10) || 0) * mult;
      var req = [];
      if (label("gw_role")) req.push("🎭 " + (en ? "Required role: @" : "Gereken rol: @") + label("gw_role"));
      if (+val("gw_level") > 0) req.push("⭐ " + (en ? "Minimum level: **" : "En az seviye: **") + val("gw_level") + "**");
      if (+val("gw_days") > 0) req.push("📅 " + (en ? "Account must be at least **" + val("gw_days") + "** days old" : "Hesap en az **" + val("gw_days") + "** günlük olmalı"));
      if (label("gw_bonus")) req.push("🍀 @" + label("gw_bonus") + (en ? " members are **2x** luckier" : " rolündekiler **2 kat** şanslı"));
      return {
        embeds: [{
          colour: "#f1c40f", title: "🎉 " + (val("gw_prize") || (en ? "Prize" : "Ödül")), footer: en ? "Giveaway #1" : "Çekiliş #1",
          description: (en ? "Press **Join** to enter!" : "Katılmak için **Katıl** butonuna bas!") + "\n\n⏰ " + (en ? "Ends" : "Bitiş") + ": <t:" + ends + ":f>\n🏆 "
            + (en ? "Winners" : "Kazanan sayısı") + ": **" + (val("gw_winners") || "1") + "**\n👤 " + (en ? "Host" : "Düzenleyen") + ": {kullanıcı}"
            + (req.length ? "\n\n**" + (en ? "Requirements" : "Şartlar") + "**\n" + req.join("\n") : "")
        }],
        components: [{ label: "🎉 " + (en ? "Join" : "Katıl"), style: "success" }]
      };
    },
    gomulu: function () {
      var fields = [0, 1, 2].map(function (i) { return { name: val("embed_fn_" + i), value: val("embed_fv_" + i), inline: val("embed_fi_" + i) }; })
        .filter(function (f) { return f.name && f.value; });
      var title = val("embed_title"), desc = val("embed_description");
      return {
        muted: !title && !desc,
        embeds: [{
          colour: val("embed_colour"), author: val("embed_author"), title: title || (en ? "Embed title" : "Gömülü mesaj başlığı"),
          description: desc || (en ? "The message text appears here." : "Mesaj metni burada görünür."), fields: fields,
          image: !!val("embed_image"), thumb: val("embed_thumbnail") ? "🖼" : "",
          footer: [val("embed_footer"), val("embed_timestamp") ? (en ? "Today" : "Bugün") : ""].filter(Boolean).join(" • ")
        }]
      };
    }
  };
  function renderForm() {
    var model = FORMS[formKind]();
    // `multi`: art arda birden çok bot mesajı (karşılama kanalı).
    (model.multi || [model]).forEach(function (m, i) { m.author = bot; AxDiscord.render(out, m, ctx, i > 0); });
    note.textContent = "";
  }
  if (FORMS[formKind] && !current) {
    form.addEventListener("input", renderForm);
    form.addEventListener("change", renderForm);
    form.addEventListener("reset", function () { setTimeout(renderForm, 0); });
  }
  // Bir mesaj kutusunun önizleme modeli (botun gerçek gönderim biçimiyle).
  function modelFor(ta) {
    var ds = ta.dataset, kind = ds.pvKind || "text";
    // `data-pv-when`: embed yalnızca o onay kutusu işaretliyse (ör. özel komutta "embed olarak gönder").
    if (ds.pvWhen) {
      var cb = ta.form && ta.form.elements[ds.pvWhen];
      if (!cb || !cb.checked) kind = "text";
    }
    var text = ta.value, empty = !text.trim();
    if (empty) text = ta.placeholder;
    var parts = SPLIT.indexOf(ta.name) >= 0 ? text.split("|").filter(function (p) { return p.trim(); }) : [text];
    var many = !empty && parts.length > 1;
    text = fill(many ? parts[0].trim() : text);
    var model = { author: bot, dm: kind === "dm", muted: empty, ephemeral: ds.pvEphemeral === "1", components: AxDiscord.buttons(ds.pvButtons) };
    if (kind === "embed") {
      model.content = ds.pvMention === "1" ? "{kullanıcı}" : "";
      model.embeds = [{
        colour: ds.pvColour || box.dataset.colour, description: text,
        title: fill(ds.pvTitleFrom ? String((ta.form && ta.form.elements[ds.pvTitleFrom] || {}).value || "") : ds.pvTitle || ""),
        footer: fill(ds.pvFooter || ""), thumb: ds.pvAvatar === "1" ? user : "", image: ds.pvImage === "1"
      }];
    } else {
      model.content = text;
    }
    return { model: model, empty: empty, many: many, count: parts.length };
  }
  function render() {
    if (!current) { if (FORMS[formKind]) renderForm(); return; }
    var r = modelFor(current);
    AxDiscord.render(out, r.model, ctx);
    note.textContent = r.empty
      ? (en ? "Empty: a ready-made text is sent." : "Boş bırakılırsa hazır metin gönderilir.")
      : r.many ? (en ? "One of " + r.count + " texts is picked at random; showing the first."
                     : r.count + " metinden biri rastgele seçilir; ilki gösteriliyor.") : "";
  }

  /* "Dene" simülasyonu: modülün olayı (üye girişi, komut, seviye atlama…) ve ardından botun mesajları,
     oynatıcıyla adım adım; zamanlayıcıda aradaki süre atlanır. Sunucuya istek atmaz. */
  function field(name) { var e = document.querySelector("form [name=\"" + name + "\"]"); return e; }
  function msg(name) { var ta = field(name); return ta && ta.matches("textarea[data-msg]") ? modelFor(ta).model : null; }
  function said(text) { return { author: user || (en ? "Member" : "Üye"), bot: false, content: text }; }
  function sys(icon, text) { return { system: text, icon: icon }; }
  function checked(name) { var e = field(name); return !!(e && e.checked); }
  function v(name) { var e = field(name); return e ? String(e.value || "").trim() : ""; }
  var SIMS = {
    karsilama: function () {
      return [sys("📥", en ? "{kullanıcı} joined the server." : "{kullanıcı} sunucuya katıldı."), msg("welcome_message"),
        checked("dm") ? msg("dm_message") : null, { skip: en ? "a few days" : "birkaç gün" },
        sys("📤", en ? "{kullanıcı} left the server." : "{kullanıcı} sunucudan ayrıldı."), msg("goodbye_message")];
    },
    "ozel-komutlar": function () { return [said("!" + (v("cmd_name") || "komut") + (en ? " hello" : " merhaba")), msg("cmd_response")]; },
    otocevap: function () { return [said(v("reply_trigger") || (en ? "hello" : "selam")), msg("reply_text")]; },
    seviye: function () {
      var m = msg("message"), dm = v("announce") === "dm";
      if (m && dm) m.dm = true;
      return [said(en ? "gg everyone!" : "herkese iyi oyunlar!"), sys("⭐", en ? "{kullanıcı} reached level 5." : "{kullanıcı} 5. seviyeye ulaştı."), m];
    },
    zamanlayici: function () {
      var every = (v("timer_every") || "1") + " " + (v("timer_unit") === "minutes" ? (en ? "minutes" : "dakika") : (en ? "hours" : "saat"));
      return [msg("timer_message"), { skip: every }, msg("timer_message"), { skip: every }, msg("timer_message")];
    },
    "dogum-gunu": function () {
      return [sys("🎂", en ? "It's {kullanıcı}'s birthday today." : "Bugün {kullanıcı} kullanıcısının doğum günü."), msg("message")];
    },
    biletler: function () { return [sys("🎫", en ? "{kullanıcı} opened a ticket." : "{kullanıcı} bir bilet açtı."), msg("intro")]; },
    topluluk: function () { return [sys("💎", en ? "{kullanıcı} boosted the server." : "{kullanıcı} sunucuya takviye yaptı."), msg("boost_message")]; }
  };
  var sim = SIMS[box.dataset.slug];
  if (sim) {
    var tryBtn = document.createElement("button");
    tryBtn.type = "button";
    tryBtn.className = "btn ghost dsimbtn";
    tryBtn.textContent = en ? "▶ Try it" : "▶ Dene";
    var stage = document.createElement("div");
    stage.hidden = true;
    tryBtn.addEventListener("click", function () {
      stage.hidden = false;
      AxDiscord.play(stage, sim().filter(Boolean), ctx);
    });
    box.append(tryBtn, stage);
  }
  document.querySelectorAll(".msged").forEach(function (ed) {
    var ta = ed.querySelector("textarea");
    ta.addEventListener("focus", function () { current = ta; render(); });
    ta.addEventListener("input", function () { current = ta; render(); });
    ed.querySelectorAll("[data-var]").forEach(function (b) {
      b.addEventListener("click", function () {
        ta.setRangeText(b.dataset.var, ta.selectionStart, ta.selectionEnd, "end");
        ta.focus();
        ta.dispatchEvent(new Event("input", { bubbles: true }));
      });
    });
  });
  // Biçimi değiştiren onay kutusu (data-pv-when) ve "Geri al" (form.reset) sonrası önizleme de dönsün.
  ["change", "input"].forEach(function (type) {
    document.addEventListener(type, function (e) {
      if (current && e.target.name && (e.target.name === current.dataset.pvWhen || e.target.name === current.dataset.pvTitleFrom)) render();
    });
  });
  document.addEventListener("reset", function () { setTimeout(render, 0); }, true);
  // Sekme değişince o sekmenin mesajı gösterilir.
  document.addEventListener("ax:sekme", function (e) {
    var ta = !e.target.contains(current) && firstIn(e.target);
    if (ta) { current = ta; render(); }
  });
  render();
})();

/* Sunucuda çizilen önizlemeler (kartlar, rozetler): `data-canli` alanlarının kaydedilmemiş değerleri adrese eklenir.
   Aynı anda tek istek gider; o sürerken yazılanların yalnız sonuncusu çizilir. Çizilemezse eldeki resim kalır. */
(function () {
  document.querySelectorAll("img[data-canli]").forEach(function (img) {
    var form = img.closest("form");
    if (!form) return;
    var base = img.getAttribute("src"), names = img.dataset.canli.split(" "), busy = false, timer;
    function wanted() {
      var query = new URLSearchParams();
      for (var i = 0; i < names.length; i++) {
        var field = form.elements[names[i]];
        if (!field) continue;
        // Yarım yazılmış adres indirilmeye çalışılmaz.
        if (/(_url|_background)$|^b_image_/.test(names[i]) && field.value && !/^https:\/\/[^\s\/]+\.[^\s\/]+\/\S/.test(field.value)) return null;
        query.append(names[i], field.value);
      }
      return query.toString();
    }
    var shown = wanted();
    function draw() {
      var query = wanted();
      if (busy || query === null || query === shown) return;
      busy = true;
      var next = new Image();
      next.onload = next.onerror = function (e) {
        busy = false;
        shown = query;
        if (e.type === "load") { Array.prototype.forEach.call(img.attributes, function (a) { if (a.name !== "src" && a.name !== "loading") next.setAttribute(a.name, a.value); }); img.replaceWith(next); img = next; }
        draw();
      };
      next.src = base + (base.indexOf("?") < 0 ? "?" : "&") + query;
    }
    function later() { clearTimeout(timer); timer = setTimeout(draw, 250); }
    ["input", "change", "reset"].forEach(function (type) { form.addEventListener(type, later); });
  });
})();

/* Aramalı kanal / rol seçici: `select[data-pick]` gizlenir (değeri o taşır), yerine yazınca süzen liste gelir.
   Kanal türü ikonu, rol rengi ve verilemeyen roller (soluk, nedeniyle) #secici JSON'undan okunur. */
(function () {
  var en = document.documentElement.lang === "en";
  var meta = { colours: {}, locked: [], news: [] };
  var raw = document.getElementById("secici");
  if (raw) { try { meta = JSON.parse(raw.textContent); } catch (e) { /* bilgi yoksa düz liste */ } }
  var count = 0;
  function lower(s) { return s.toLocaleLowerCase("tr"); }
  document.querySelectorAll("select[data-pick]").forEach(function (sel) {
    var kind = sel.dataset.pick;
    var items = Array.prototype.map.call(sel.options, function (o) {
      return { value: o.value, label: o.textContent.replace(/^[#@] /, ""), locked: null, colour: null };
    });
    if (sel.hasAttribute("data-kilitli")) {
      meta.locked.forEach(function (r) { items.push({ value: r.id, label: r.name, locked: r.why, colour: r.c }); });
    }
    var id = "secici-" + (++count);
    var wrap = document.createElement("div"); wrap.className = "cbx";
    var input = document.createElement("input");
    input.type = "text"; input.className = "cbx-in"; input.autocomplete = "off";
    input.setAttribute("role", "combobox"); input.setAttribute("aria-expanded", "false");
    input.setAttribute("aria-controls", id); input.setAttribute("aria-autocomplete", "list");
    var label = sel.closest("label");
    var caption = label && label.querySelector(":scope > span");
    if (caption) input.setAttribute("aria-label", caption.textContent);
    var list = document.createElement("ul");
    list.id = id; list.className = "cbx-list"; list.setAttribute("role", "listbox"); list.hidden = true;
    wrap.appendChild(input); wrap.appendChild(list);
    sel.hidden = true;
    sel.parentNode.insertBefore(wrap, sel.nextSibling);
    var shown = [], cursor = 0;

    function current() { var o = sel.options[sel.selectedIndex]; return o ? o.textContent : ""; }
    function icon(it) {
      if (!it.value) return "";
      if (kind === "kanal") {
        return "<svg class=\"i\" aria-hidden=\"true\"><use href=\"/panel/icons.svg#" + (meta.news.indexOf(it.value) >= 0 ? "megaphone" : "hash") + "\"/></svg>";
      }
      if (kind === "rol") return "<i class=\"dot\" style=\"background:" + (it.colour || meta.colours[it.value] || "var(--muted)") + "\"></i>";
      return "";
    }
    function draw() {
      list.innerHTML = "";
      shown.forEach(function (it, i) {
        var li = document.createElement("li");
        li.id = id + "-" + i; li.setAttribute("role", "option");
        li.setAttribute("aria-selected", String(i === cursor));
        li.innerHTML = icon(it) + "<span></span>" + (it.locked ? "<small></small>" : "");
        li.querySelector("span").textContent = it.label;
        if (it.locked) {
          li.className = "locked"; li.setAttribute("aria-disabled", "true");
          li.querySelector("small").textContent = it.locked;
        }
        li.addEventListener("mousedown", function (e) { e.preventDefault(); pick(it); });
        list.appendChild(li);
      });
      if (!shown.length) {
        var none = document.createElement("li");
        none.className = "none"; none.textContent = en ? "No match" : "Eşleşme yok";
        list.appendChild(none);
      }
      input.setAttribute("aria-activedescendant", shown.length ? id + "-" + cursor : "");
      var active = list.children[cursor];
      if (active) active.scrollIntoView({ block: "nearest" });
    }
    function render(q) {
      q = lower(q);
      shown = items.filter(function (it) { return !q || lower(it.label).indexOf(q) >= 0; });
      cursor = Math.max(0, shown.findIndex(function (it) { return it.value === sel.value && !it.locked; }));
      draw();
    }
    function open() {
      if (!list.hidden) return;
      list.hidden = false; input.setAttribute("aria-expanded", "true");
      input.select(); render("");
    }
    function close() { list.hidden = true; input.setAttribute("aria-expanded", "false"); input.value = current(); }
    function pick(it) {
      if (it.locked) return;
      sel.value = it.value;
      sel.dispatchEvent(new Event("change", { bubbles: true }));
      close();
    }
    input.addEventListener("focus", open);
    input.addEventListener("click", open);
    input.addEventListener("blur", close);
    input.addEventListener("input", function () {
      list.hidden = false; input.setAttribute("aria-expanded", "true"); render(input.value);
    });
    input.addEventListener("keydown", function (e) {
      if (list.hidden) {
        if (e.key === "ArrowDown" || e.key === "Enter") { e.preventDefault(); open(); }
        return;
      }
      if (e.key === "ArrowDown") { e.preventDefault(); cursor = Math.min(cursor + 1, shown.length - 1); draw(); }
      else if (e.key === "ArrowUp") { e.preventDefault(); cursor = Math.max(cursor - 1, 0); draw(); }
      else if (e.key === "Enter") { e.preventDefault(); if (shown[cursor]) pick(shown[cursor]); }
      else if (e.key === "Escape") { e.preventDefault(); close(); }
    });
    // "Geri al" (form.reset) sonrası görünen ad da dönsün.
    if (sel.form) sel.form.addEventListener("reset", function () { setTimeout(close, 0); });
    input.value = current();
  });
})();

// Otomasyon simülasyonu (Test Et). CSP satır içi betiğe izin vermediği için burada; sonuç textContent ile yazılır.
(() => {
  const en = document.documentElement.lang === "en";
  const T = (tr, eng) => (en ? eng : tr);
  const el = (tag, text, color) => {
    const node = document.createElement(tag);
    if (text != null) node.textContent = String(text);
    if (color) node.style.color = color;
    return node;
  };
  const list = (title, items) => {
    const box = el("div"); box.style.marginBottom = "8px";
    box.append(el("strong", title));
    const ul = el("ul"); ul.style.margin = "4px 0 0 16px"; ul.style.padding = "0";
    items.forEach(li => ul.append(li));
    box.append(ul);
    return box;
  };
  // Seçicilerdeki adlar: akıştaki <@&id> / <#id> hapları gerçek rol / kanal adıyla görünsün.
  const names = pick => {
    const map = {};
    document.querySelectorAll("select[data-pick=" + pick + "] option").forEach(o => {
      if (o.value) map[o.value] = o.textContent.replace(/^[@#]\s*/, "").trim();
    });
    return map;
  };
  const simCtx = () => ({ en, user: T("Test üyesi", "Test member"), roles: names("rol"), channels: names("kanal") });
  const botName = () => (document.getElementById("onizleme") || { dataset: {} }).dataset.bot || "AxBot";
  // Tetikleyici olayın akıştaki ilk adımı (automations::Trigger kodları).
  const EVENTS = {
    member_join: ["📥", T("{kullanıcı} sunucuya katıldı.", "{kullanıcı} joined the server.")],
    member_leave: ["📤", T("{kullanıcı} sunucudan ayrıldı.", "{kullanıcı} left the server.")],
    role_added: ["➕", T("{kullanıcı} bir rol aldı.", "{kullanıcı} got a role.")],
    role_removed: ["➖", T("{kullanıcı} bir rolü kaybetti.", "{kullanıcı} lost a role.")],
    reaction: ["😀", T("{kullanıcı} bir mesaja tepki verdi.", "{kullanıcı} reacted to a message.")],
    thread_created: ["🧵", T("{kullanıcı} bir alt başlık açtı.", "{kullanıcı} created a thread.")],
    stream_went_live: ["🔴", T("Yayın başladı.", "The stream went live.")],
    stream_went_offline: ["⚫", T("Yayın bitti.", "The stream ended.")],
    button_press: ["🔘", T("{kullanıcı} düğmeye bastı.", "{kullanıcı} pressed the button.")],
    message_deleted: ["🗑", T("{kullanıcı} bir mesajını sildi.", "{kullanıcı} deleted a message.")],
    voice_join: ["🎙", T("{kullanıcı} ses kanalına girdi.", "{kullanıcı} joined a voice channel.")],
    voice_leave: ["🔇", T("{kullanıcı} ses kanalından çıktı.", "{kullanıcı} left a voice channel.")],
    scheduled: ["⏰", T("Saat geldi.", "It is time.")],
    level_up: ["🆙", T("{kullanıcı} seviye atladı.", "{kullanıcı} levelled up.")],
    achievement_unlocked: ["🏆", T("{kullanıcı} bir başarım açtı.", "{kullanıcı} unlocked an achievement.")]
  };
  /* Otomasyon adımları: { trigger, content, emoji, matched, actions: [{ kind, preview }] } → oynatıcı adımları.
     Sunucudaki deneme (dry-run) sonucu da hazır şablonların kayıtlı demosu da bunu kullanır. */
  function automationSteps(spec) {
    const steps = [], sys = (icon, text, muted) => steps.push({ system: text, icon, muted });
    if (spec.trigger === "message" || spec.trigger === "message_edited") steps.push({ author: T("Test üyesi", "Test member"), bot: false, content: spec.content || T("merhaba", "hello") });
    else {
      const ev = EVENTS[spec.trigger] || ["⚡", T("Olay: ", "Event: ") + (spec.trigger || "?")];
      sys(ev[0], ev[1] + (spec.trigger === "reaction" && spec.emoji ? " " + spec.emoji : ""));
    }
    if (spec.matched === false) { sys("⏸", T("Koşullar eşleşmedi; bot hiçbir şey yapmaz.", "Conditions not matched; the bot does nothing."), true); return steps; }
    const rest = text => String(text || "").replace(/^[^:]*:\s*/, "");
    (spec.actions || []).forEach(a => {
      switch (a.kind) {
        case "message": steps.push({ author: botName(), content: a.preview }); break;
        case "dm": steps.push({ author: botName(), dm: true, content: a.preview }); break;
        case "add_roles": sys("➕", T("{kullanıcı} rol aldı: ", "{kullanıcı} got roles: ") + rest(a.preview)); break;
        case "remove_roles": sys("➖", T("{kullanıcı} rolü alındı: ", "{kullanıcı} lost roles: ") + rest(a.preview)); break;
        case "react": sys("😀", T("Mesaja tepki eklendi: ", "Reaction added: ") + rest(a.preview)); break;
        case "thread": sys("🧵", T("Alt başlık açıldı: ", "Thread created: ") + rest(a.preview)); break;
        case "delete": sys("🗑", T("Tetikleyen mesaj silindi.", "The triggering message was deleted.")); break;
        case "webhook": sys("🔗", T("Webhook isteği gönderilir.", "A webhook request is sent.")); break;
        case "wait": sys("⏳", a.preview, true); break;
        case "reply": steps.push({ author: botName(), content: a.preview }); break;
        case "ephemeral": steps.push({ author: botName(), ephemeral: true, content: a.preview }); break;
        case "xp": sys("✨", "{kullanıcı}: " + a.preview); break;
        case "money": sys("💰", "{kullanıcı}: " + a.preview); break;
        case "pin": sys("📌", T("Mesaj sabitlendi.", "The message was pinned.")); break;
        case "unreact": sys("↩", T("Tepki kaldırıldı.", "The reaction was removed.")); break;
        case "nick": sys("🏷", T("Takma ad: ", "Nickname: ") + a.preview.split("{isim}").join(T("Test üyesi", "Test member"))); break;
        case "timeout": sys("🔇", T("{kullanıcı} susturuldu: ", "{kullanıcı} timed out: ") + a.preview); break;
        default: sys("•", (a.action_type || a.kind) + ": " + a.preview);
      }
    });
    return steps;
  }
  // Simülatör akışı (G5.5): sunucunun deneme sonucu, oynatıcıyla adım adım.
  function timeline(data, trigger, content) {
    const view = el("div");
    if (typeof AxDiscord === "undefined") return view;
    AxDiscord.play(view, automationSteps({ trigger, content, matched: data.matched, actions: data.planned_actions }), simCtx());
    return view;
  }
  // Hazır otomasyon şablonlarının kayıtlı demosu: şablon alanlarından (a_*) adımlar, sunucuya gitmeden.
  document.querySelectorAll("[data-demo]").forEach(b => b.addEventListener("click", () => {
    let f = {};
    try { f = JSON.parse(b.dataset.demo); } catch (e) { return; }
    const fill = s => String(s || "").split("{isim}").join(T("Test üyesi", "Test member")).split("{sunucu}").join(document.querySelector("#onizleme")?.dataset.guild || T("Sunucu", "Server"));
    const actions = [];
    if (f.a_message) actions.push({ kind: "message", preview: fill(f.a_message) });
    if (f.a_dm) actions.push({ kind: "dm", preview: fill(f.a_dm) });
    if (f.a_react) actions.push({ kind: "react", preview: ": " + f.a_react });
    if (f.a_thread) actions.push({ kind: "thread", preview: ": " + fill(f.a_thread) });
    if (f.a_delete === "1") actions.push({ kind: "delete", preview: "" });
    if (f.a_delay) actions.unshift({ kind: "wait", preview: T("Eylemler " + f.a_delay + " dakika sonra yapılır.", "Actions run after " + f.a_delay + " minutes.") });
    if (f.a_reply) actions.push({ kind: "reply", preview: fill(f.a_reply).split("{mesaj}").join("5") });
    if (f.a_ephemeral) actions.push({ kind: "ephemeral", preview: fill(f.a_ephemeral) });
    if (f.a_xp) actions.push({ kind: "xp", preview: "+" + f.a_xp + " XP" });
    if (f.a_pin === "1") actions.push({ kind: "pin", preview: "" });
    if (f.a_unreact === "1") actions.push({ kind: "unreact", preview: "" });
    if (f.a_nick_add) actions.push({ kind: "nick", preview: f.a_nick_add + "{isim}" });
    const box = document.getElementById("demo-box");
    if (!box || typeof AxDiscord === "undefined") return;
    box.hidden = false;
    const title = document.createElement("p");
    title.className = "note";
    title.textContent = T("Kayıtlı demo: ", "Recorded demo: ") + b.textContent.replace(/^▶\s*/, "");
    const view = document.createElement("div");
    box.replaceChildren(title, view);
    AxDiscord.play(view, automationSteps({ trigger: f.a_trigger, content: f.a_keyword ? T("Bir sorum var", "I have a question") + " " + f.a_keyword : "", emoji: f.a_emoji, actions }), simCtx());
  }));
  function render(box, data, trigger, content) {
    const wrap = el("div");
    wrap.style.cssText = "background:var(--sunken);border:1px solid var(--line);border-radius:6px;padding:10px;font-size:.85em";
    const badge = data.matched
      ? el("b", T("● Koşullar eşleşti (eylemler çalıştırılır)", "● Conditions matched (actions would run)"), "var(--ok)")
      : el("b", T("○ Koşullar eşleşmedi (eylemler çalıştırılmaz)", "○ Conditions not matched (actions would not run)"), "var(--err)");
    const head = el("div"); head.style.marginBottom = "8px"; head.append(badge); wrap.append(head);
    wrap.append(timeline(data, trigger, content));
    wrap.append(list(T("Koşul kontrolleri:", "Condition checks:"), (data.condition_results || []).map(c => {
      const li = el("li");
      li.append(el("span", c.passed ? "✓ " : "✗ ", c.passed ? "var(--ok)" : "var(--err)"), el("b", c.name + ": "), document.createTextNode(c.reason));
      return li;
    })));
    if (data.rendered_message) {
      const row = el("div"); row.style.marginBottom = "6px";
      row.append(el("b", T("Mesaj önizleme: ", "Message preview: ")), el("code", data.rendered_message));
      wrap.append(row);
    }
    if (data.planned_actions && data.planned_actions.length) {
      wrap.append(list(T("Planlanan eylemler:", "Planned actions:"), data.planned_actions.map(a => {
        const li = el("li");
        li.append(el("b", a.action_type), document.createTextNode(" (" + a.target + "): " + a.preview));
        return li;
      })));
    }
    const wc = data.webhook_check;
    if (wc) {
      const row = el("div");
      row.append(el("b", T("Webhook denetimi: ", "Webhook check: ")), document.createTextNode(wc.ssrf_status));
      if (wc.probe_attempted && wc.probe_status_code) row.append(el("span", T(" | Yanıt: HTTP ", " | Response: HTTP ") + wc.probe_status_code + " (" + wc.probe_latency_ms + " ms)", "var(--ok)"));
      else if (wc.probe_attempted && wc.probe_error) row.append(el("span", T(" | Hata: ", " | Error: ") + wc.probe_error, "var(--err)"));
      wrap.append(row);
    }
    box.replaceChildren(wrap);
  }
  // Yapay zekâ karakter denemesi (G13).
  document.addEventListener("click", async e => {
    const btn = e.target.closest("[data-yz-dene]");
    if (!btn) return;
    const out = document.getElementById("yz-dene-sonuc");
    const message = document.getElementById("yz-dene-mesaj")?.value || "";
    if (!out || !message.trim()) return;
    const csrf = btn.closest("form")?.querySelector("input[name=csrf]")?.value || "";
    btn.disabled = true;
    out.textContent = T("Yazıyor…", "Typing…");
    try {
      const r = await fetch("/panel/sunucu/" + btn.dataset.yzDene + "/yz/dene", {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json", "X-CSRF": csrf },
        body: JSON.stringify({ character: document.getElementById("yz-dene-karakter")?.value || "", message }),
      });
      if (!r.ok) throw new Error("HTTP " + r.status);
      out.textContent = (await r.json()).text;
    } catch (err) {
      out.textContent = T("Deneme başarısız: ", "Test failed: ") + err.message;
    } finally {
      btn.disabled = false;
    }
  });
  document.addEventListener("click", async e => {
    const toggle = e.target.closest("[data-dryrun-toggle]");
    if (toggle) {
      const box = document.getElementById("dryrun-box-" + toggle.dataset.dryrunToggle);
      if (box) { box.hidden = !box.hidden; toggle.setAttribute("aria-expanded", String(!box.hidden)); }
      return;
    }
    const run = e.target.closest("[data-dryrun]");
    if (!run) return;
    const id = run.dataset.dryrun;
    const value = name => document.getElementById("dr-" + name + "-" + id);
    const box = value("res");
    const csrf = run.closest("form")?.querySelector("input[name=csrf]")?.value || "";
    box.hidden = false;
    box.replaceChildren(el("span", T("Simülasyon çalıştırılıyor…", "Running simulation…"), "var(--muted)"));
    run.disabled = true;
    try {
      const r = await fetch("/panel/sunucu/" + run.dataset.guild + "/otomasyon/test", {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json", "X-CSRF": csrf },
        body: JSON.stringify({
          automation_id: Number(id),
          input: {
            trigger: run.dataset.trigger,
            content: value("content").value,
            streamer: value("streamer").value,
            platform: value("streamer").value,
            title: value("title").value,
            probe_webhook: value("probe").checked,
          },
        }),
      });
      if (!r.ok) throw new Error("HTTP " + r.status);
      render(box, await r.json(), run.dataset.trigger, value("content").value);
    } catch (err) {
      box.replaceChildren(el("span", T("Simülasyon isteği başarısız: ", "Simulation request failed: ") + err.message, "var(--err)"));
    } finally {
      run.disabled = false;
    }
  });
})();

/* Küçük görsel yükleme: dosya, gizli alana data URL olarak yazılır (ör. para ikonu). */
(function () {
  const en = document.documentElement.lang === "en";
  document.querySelectorAll("input[type=file][data-into]").forEach(function (input) {
    input.addEventListener("change", function () {
      const target = input.form && input.form.querySelector('input[name="' + input.dataset.into + '"]');
      const file = input.files && input.files[0];
      if (!target) return;
      target.value = "";
      input.setCustomValidity("");
      if (!file) return;
      const max = Number(input.dataset.max || 0);
      if (max && file.size > max) {
        input.setCustomValidity(en ? "The file is too large." : "Dosya çok büyük.");
        input.reportValidity();
        input.value = "";
        return;
      }
      const reader = new FileReader();
      reader.onload = function () {
        target.value = String(reader.result || "");
        target.dispatchEvent(new Event("change", { bubbles: true }));
      };
      reader.readAsDataURL(file);
    });
  });
})();

/* Emoji stüdyosu (G14): yükleme kırpması, parçalardan oluşturucu ve hazır galeri. Parçalar AxBot'un kendi çizimidir. */
(function () {
  const data = document.querySelector('input[name="yeni_veri"]');
  if (!data) return;
  const en = document.documentElement.lang === "en";
  const T = (tr, eng) => (en ? eng : tr);
  const form = data.form;
  const nameInput = form.querySelector("[data-emoji-ad]");
  const preview = form.querySelector("[data-emoji-onizleme]");
  const show = url => { if (preview) { preview.src = url; preview.hidden = !url; } };
  const slug = s => String(s || "").toLowerCase()
    .replace(/[çÇ]/g, "c").replace(/[ğĞ]/g, "g").replace(/[ıİI]/g, "i").replace(/[öÖ]/g, "o").replace(/[şŞ]/g, "s").replace(/[üÜ]/g, "u")
    .replace(/\.[a-z0-9]+$/, "").replace(/[^a-z0-9]+/g, "_").replace(/^_+|_+$/g, "").slice(0, 32);

  // Yüklenen durağan resim: ortadan kare kırpılır, 128×128 PNG'ye küçültülür. GIF olduğu gibi kalır.
  const file = form.querySelector("[data-emoji-kirp]");
  if (file) file.addEventListener("change", () => {
    delete data.dataset.kirpildi;
    const f = file.files && file.files[0];
    if (f && nameInput && !nameInput.value) nameInput.value = slug(f.name);
  });
  data.addEventListener("change", () => {
    const url = data.value;
    if (!url || data.dataset.kirpildi) { show(url); return; }
    if (url.startsWith("data:image/gif")) { show(url); return; }
    const img = new Image();
    img.onload = () => {
      const side = Math.min(img.naturalWidth, img.naturalHeight);
      const canvas = document.createElement("canvas");
      canvas.width = canvas.height = 128;
      canvas.getContext("2d").drawImage(img, (img.naturalWidth - side) / 2, (img.naturalHeight - side) / 2, side, side, 0, 0, 128, 128);
      data.dataset.kirpildi = "1";
      data.value = canvas.toDataURL("image/png");
      show(data.value);
    };
    img.src = url;
  });

  // ---- Parçalar (128×128 görünüm alanı)
  const SHAPES = {
    daire: c => `<circle cx="64" cy="64" r="58" fill="${c}" stroke="#0003" stroke-width="3"/>`,
    kare: c => `<rect x="8" y="8" width="112" height="112" rx="30" fill="${c}" stroke="#0003" stroke-width="3"/>`,
    kalp: c => `<path d="M64 116C20 84 6 60 10 38 14 16 42 8 64 32 86 8 114 16 118 38 122 60 108 84 64 116Z" fill="${c}" stroke="#0003" stroke-width="3"/>`,
  };
  const EYES = {
    nokta: `<circle cx="44" cy="52" r="8" fill="#222"/><circle cx="84" cy="52" r="8" fill="#222"/>`,
    mutlu: `<path d="M34 54q10-14 20 0M74 54q10-14 20 0" stroke="#222" stroke-width="6" fill="none" stroke-linecap="round"/>`,
    kirp: `<circle cx="44" cy="52" r="8" fill="#222"/><path d="M74 54q10-8 20 0" stroke="#222" stroke-width="6" fill="none" stroke-linecap="round"/>`,
    saskin: `<circle cx="44" cy="50" r="13" fill="#fff" stroke="#222" stroke-width="3"/><circle cx="84" cy="50" r="13" fill="#fff" stroke="#222" stroke-width="3"/><circle cx="44" cy="50" r="5" fill="#222"/><circle cx="84" cy="50" r="5" fill="#222"/>`,
    kizgin: `<path d="M32 40l22 10M96 40l-22 10" stroke="#222" stroke-width="6" stroke-linecap="round"/><circle cx="44" cy="56" r="7" fill="#222"/><circle cx="84" cy="56" r="7" fill="#222"/>`,
    uykulu: `<path d="M34 54h20M74 54h20" stroke="#222" stroke-width="6" stroke-linecap="round"/>`,
    kalp: `<path d="M44 62c-12-8-14-14-12-18 2-5 9-6 12 0 3-6 10-5 12 0 2 4 0 10-12 18ZM84 62c-12-8-14-14-12-18 2-5 9-6 12 0 3-6 10-5 12 0 2 4 0 10-12 18Z" fill="#e0245e"/>`,
    yildiz: `<path d="M44 40l4 9 10 1-8 6 3 10-9-6-9 6 3-10-8-6 10-1ZM84 40l4 9 10 1-8 6 3 10-9-6-9 6 3-10-8-6 10-1Z" fill="#f5b800" stroke="#222" stroke-width="2"/>`,
  };
  const MOUTHS = {
    gulumseme: `<path d="M40 80q24 22 48 0" stroke="#222" stroke-width="6" fill="none" stroke-linecap="round"/>`,
    kahkaha: `<path d="M36 76h56q-4 30-28 30t-28-30Z" fill="#7a2a2a" stroke="#222" stroke-width="4" stroke-linejoin="round"/><path d="M40 78h48v6H40Z" fill="#fff"/>`,
    duz: `<path d="M44 86h40" stroke="#222" stroke-width="6" stroke-linecap="round"/>`,
    o: `<ellipse cx="64" cy="88" rx="10" ry="13" fill="#7a2a2a" stroke="#222" stroke-width="4"/>`,
    dil: `<path d="M40 80q24 18 48 0" stroke="#222" stroke-width="6" fill="none" stroke-linecap="round"/><path d="M58 88h16v8a8 8 0 0 1-16 0Z" fill="#ff7b9c" stroke="#222" stroke-width="3"/>`,
    uzgun: `<path d="M42 96q22-20 44 0" stroke="#222" stroke-width="6" fill="none" stroke-linecap="round"/>`,
    sirit: `<path d="M40 82q30 10 48-6" stroke="#222" stroke-width="6" fill="none" stroke-linecap="round"/>`,
  };
  const EXTRAS = {
    yok: "",
    gozluk: `<path d="M24 46h80" stroke="#222" stroke-width="4"/><rect x="26" y="40" width="34" height="24" rx="8" fill="#111"/><rect x="68" y="40" width="34" height="24" rx="8" fill="#111"/>`,
    numara: `<circle cx="44" cy="52" r="15" fill="none" stroke="#333" stroke-width="4"/><circle cx="84" cy="52" r="15" fill="none" stroke="#333" stroke-width="4"/><path d="M59 52h10" stroke="#333" stroke-width="4"/>`,
    gozyasi: `<path d="M38 64q-6 12 0 16 6-4 0-16Z" fill="#4aa3ff"/>`,
    kizarma: `<ellipse cx="32" cy="74" rx="10" ry="6" fill="#ff6b8a" opacity=".55"/><ellipse cx="96" cy="74" rx="10" ry="6" fill="#ff6b8a" opacity=".55"/>`,
    tac: `<path d="M34 22l10 14 20-20 20 20 10-14v20H34Z" fill="#f5b800" stroke="#a06d00" stroke-width="3" stroke-linejoin="round"/>`,
    ter: `<path d="M102 26q-8 14 0 18 8-4 0-18Z" fill="#4aa3ff"/>`,
    el: `<g transform="translate(92 78) rotate(-15)"><rect x="0" y="10" width="26" height="30" rx="10" fill="#f7c86a" stroke="#0004" stroke-width="2"/><rect x="0" y="-4" width="6" height="20" rx="3" fill="#f7c86a" stroke="#0004" stroke-width="2"/><rect x="7" y="-8" width="6" height="22" rx="3" fill="#f7c86a" stroke="#0004" stroke-width="2"/><rect x="14" y="-6" width="6" height="20" rx="3" fill="#f7c86a" stroke="#0004" stroke-width="2"/><rect x="21" y="0" width="5" height="16" rx="2.5" fill="#f7c86a" stroke="#0004" stroke-width="2"/></g>`,
    onay: `<circle cx="100" cy="100" r="20" fill="#2ecc71" stroke="#fff" stroke-width="3"/><path d="M91 100l6 6 12-12" stroke="#fff" stroke-width="5" fill="none" stroke-linecap="round" stroke-linejoin="round"/>`,
  };
  const COLORS = ["#FFCC33", "#FF9F43", "#FF6B6B", "#FF8FC7", "#A29BFE", "#54A0FF", "#2ECC71", "#C8D6E5"];
  const svg = p => `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128" width="128" height="128">${(SHAPES[p.shape] || SHAPES.daire)(p.color)}${EYES[p.eyes] || ""}${MOUTHS[p.mouth] || ""}${EXTRAS[p.extra] || ""}</svg>`;

  // SVG → 128×128 PNG data URL → yükleme alanı; `submit` ise form hemen kaydedilir.
  function place(p, name, submit) {
    const img = new Image();
    img.onload = () => {
      const canvas = document.createElement("canvas");
      canvas.width = canvas.height = 128;
      canvas.getContext("2d").drawImage(img, 0, 0, 128, 128);
      data.dataset.kirpildi = "1";
      data.value = canvas.toDataURL("image/png");
      show(data.value);
      if (nameInput) nameInput.value = slug(name) || "axbot_emoji";
      if (submit) form.requestSubmit();
    };
    img.src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(svg(p));
  }

  const studio = form.querySelector("[data-emoji-studio]");
  if (studio) {
    const state = { shape: "daire", color: COLORS[0], eyes: "nokta", mouth: "gulumseme", extra: "yok" };
    const view = document.createElement("div");
    view.style.cssText = "width:128px;height:128px;margin-bottom:8px";
    const pick = (label, key, list) => {
      const sel = document.createElement("select");
      Object.keys(list).forEach(k => sel.add(new Option(k, k, false, k === state[key])));
      sel.addEventListener("change", () => { state[key] = sel.value; draw(); });
      const wrap = document.createElement("label");
      wrap.style.cssText = "display:inline-block;margin:0 10px 6px 0";
      wrap.append(label + " ", sel);
      return wrap;
    };
    const colors = document.createElement("div");
    COLORS.forEach(c => {
      const b = document.createElement("button");
      b.type = "button";
      b.title = c;
      b.style.cssText = `width:26px;height:26px;border-radius:50%;margin:0 4px 6px 0;padding:0;border:2px solid #0003;background:${c}`;
      b.addEventListener("click", () => { state.color = c; draw(); });
      colors.append(b);
    });
    const name = document.createElement("input");
    name.type = "text";
    name.placeholder = T("emoji adı", "emoji name");
    name.maxLength = 32;
    const put = document.createElement("button");
    put.type = "button";
    put.className = "btn";
    put.textContent = T("➕ Sunucuya ekle", "➕ Add to server");
    put.addEventListener("click", () => place(state, name.value || state.eyes + "_" + state.mouth, true));
    function draw() { view.innerHTML = svg(state); }
    studio.append(view, colors,
      pick(T("Şekil", "Shape"), "shape", SHAPES), pick(T("Gözler", "Eyes"), "eyes", EYES),
      pick(T("Ağız", "Mouth"), "mouth", MOUTHS), pick(T("Ek", "Extra"), "extra", EXTRAS),
      document.createElement("br"), name, document.createTextNode(" "), put);
    draw();
  }

  // Hazır galeri: oluşturucu parçalarının seçilmiş birleşimleri.
  const GALLERY = [
    ["mutlu", "mutlu gülümseme happy smile", "daire", 0, "nokta", "gulumseme", "yok"],
    ["kahkaha", "kahkaha gülme lol laugh", "daire", 0, "mutlu", "kahkaha", "yok"],
    ["goz_kirp", "göz kırpma wink", "daire", 0, "kirp", "sirit", "yok"],
    ["havali", "havalı güneş gözlüğü cool", "daire", 0, "nokta", "sirit", "gozluk"],
    ["asik", "aşık kalp love", "daire", 3, "kalp", "gulumseme", "kizarma"],
    ["yildiz_goz", "yıldız hayran star", "daire", 0, "yildiz", "kahkaha", "yok"],
    ["saskin", "şaşkın şok wow", "daire", 0, "saskin", "o", "yok"],
    ["kizgin", "kızgın sinirli angry", "daire", 2, "kizgin", "uzgun", "yok"],
    ["uzgun", "üzgün ağlama sad cry", "daire", 5, "uykulu", "uzgun", "gozyasi"],
    ["uykulu", "uykulu yorgun sleepy", "daire", 4, "uykulu", "duz", "yok"],
    ["dil", "dil şaka tongue", "daire", 0, "kirp", "dil", "yok"],
    ["terli", "ter gergin sweat", "daire", 0, "mutlu", "sirit", "ter"],
    ["selam", "selam el sallama hi wave", "daire", 0, "mutlu", "gulumseme", "el"],
    ["kral", "kral taç king crown", "daire", 0, "nokta", "sirit", "tac"],
    ["inek", "inek gözlük nerd", "daire", 7, "nokta", "dil", "numara"],
    ["onayli", "onay tamam ok check", "daire", 6, "mutlu", "gulumseme", "onay"],
    ["kalp_mutlu", "kalp sevgi heart", "kalp", 2, "mutlu", "gulumseme", "yok"],
    ["kalp_asik", "kalp aşık heart love", "kalp", 3, "kalp", "kahkaha", "kizarma"],
    ["kup_mutlu", "küp kare cube", "kare", 5, "nokta", "gulumseme", "yok"],
    ["kup_havali", "küp havalı cube cool", "kare", 4, "nokta", "sirit", "gozluk"],
    ["kup_saskin", "küp şaşkın cube wow", "kare", 6, "saskin", "o", "yok"],
    ["robot_kral", "kral mor taç crown", "kare", 4, "yildiz", "sirit", "tac"],
  ].map(([n, t, shape, c, eyes, mouth, extra]) => ({ n, t, p: { shape, color: COLORS[c], eyes, mouth, extra } }));
  const gallery = form.querySelector("[data-emoji-galeri]");
  const search = form.querySelector("[data-emoji-ara]");
  if (gallery) {
    const tiles = GALLERY.map(g => {
      const b = document.createElement("button");
      b.type = "button";
      b.title = ":" + g.n + ":";
      b.style.cssText = "width:72px;padding:4px;background:var(--sunken);border:1px solid var(--line);border-radius:8px;font-size:.7em";
      b.innerHTML = svg(g.p).replace('width="128" height="128"', 'width="48" height="48"') + "<br>" + g.n;
      b.addEventListener("click", () => { b.disabled = true; place(g.p, g.n, true); });
      gallery.append(b);
      return [g, b];
    });
    if (search) search.addEventListener("input", () => {
      const q = slug(search.value).replace(/_/g, " ");
      tiles.forEach(([g, b]) => { b.hidden = !!q && !(g.n + " " + slug(g.t).replace(/_/g, " ")).includes(q); });
    });
  }
})();

// ---- Canlı bağlantı: oturum açık her sayfada tek WebSocket. Sunucu sayfasında olaylar "Canlı akış"a eklenir.
(function () {
  var badge = document.getElementById("ws-live-badge");
  if (!badge) return; // giriş ve hata sayfalarında oturum yok
  var en = document.documentElement.lang === "en";
  var feed = document.getElementById("canli-akis");
  var lastTrack = "";
  function line(ev) {
    var d = ev.data;
    switch (ev.type) {
      case "member_flow": return (d.joined ? "📥 " : "📤 ") + d.tag + (d.joined ? (en ? " joined" : " sunucuya katıldı") : (en ? " left" : " sunucudan ayrıldı"));
      case "moderation": return d.action + " · " + d.target;
      case "ticket": return "🎫 " + (en ? "Ticket #" : "Bilet #") + d.ticket_id + " " + (d.status === "open" ? (en ? "opened" : "açıldı") : (en ? "closed" : "kapandı"));
      case "track_change":
        if (d.title === lastTrack) return null; // duraklatıp devam etme
        lastTrack = d.title;
        return "🎵 " + d.title + (d.artist ? " · " + d.artist : "");
      case "stream_status": return d.live ? "🔴 " + d.streamer + (en ? " is live" : " yayında") + (d.title ? ": " + d.title : "") : null;
    }
    return null;
  }
  function add(ev) {
    if (!feed || !ev.data || ev.data.guild_id !== feed.getAttribute("data-guild")) return;
    var text = line(ev);
    if (!text) return;
    var empty = feed.querySelector(".note");
    if (empty) empty.remove();
    var li = document.createElement("li");
    var time = document.createElement("time");
    time.textContent = new Date().toLocaleTimeString(en ? "en-GB" : "tr-TR", { hour: "2-digit", minute: "2-digit" });
    li.append(time, " " + text);
    feed.prepend(li);
    while (feed.children.length > 30) feed.lastElementChild.remove();
  }
  function status(live) {
    badge.textContent = live ? (en ? "● Live" : "● Canlı") : (en ? "○ Connecting" : "○ Bağlanıyor");
    badge.style.color = live ? "var(--ok)" : "var(--warn)";
  }
  function tell(ev) { document.dispatchEvent(new CustomEvent("ax:canli", { detail: ev })); }
  function connect() {
    var ws = new WebSocket((location.protocol === "https:" ? "wss://" : "ws://") + location.host + "/panel/ws");
    // Bağlantı kopukken olanlar kaçmış olabilir: dinleyen sayfa parçaları durumu yeniden okur.
    ws.onopen = function () { status(true); tell({ type: "baglandi" }); };
    ws.onmessage = function (e) { try { var ev = JSON.parse(e.data); add(ev); tell(ev); } catch (err) {} };
    ws.onclose = function () { status(false); setTimeout(connect, 3000); };
  }
  connect();
})();

// ---- Canlı müzik kumandası (müzik modülü, "Şu an çalan"): bkz. player.rs.
(function () {
  var root = document.getElementById("calan");
  if (!root) return;
  var en = document.documentElement.lang === "en", guild = root.getAttribute("data-guild");
  var url = "/panel/sunucu/" + guild + "/calan", csrf = root.closest("form").querySelector("input[name=csrf]").value;
  var boxes = {}, timer = 0, reading = 0, lost = false, shown = null;
  function T(tr, e) { return en ? e : tr; }
  function el(tag, cls, text) { var n = document.createElement(tag); if (cls) n.className = cls; if (text) n.textContent = text; return n; }
  function clock(s) {
    s = Math.max(0, Math.floor(s));
    var h = Math.floor(s / 3600), m = Math.floor(s / 60) % 60, sec = ("0" + s % 60).slice(-2);
    return h ? h + ":" + ("0" + m).slice(-2) + ":" + sec : m + ":" + sec;
  }
  function button(text, label, run) {
    var b = el("button", "ghost", text);
    b.type = "button"; b.title = label; b.setAttribute("aria-label", label);
    b.onclick = run;
    return b;
  }
  function title(node, t) {
    node.replaceChildren();
    if (/^https?:\/\//.test(t.adres || "")) {
      var a = el("a", "", t.ad); a.href = t.adres; a.target = "_blank"; a.rel = "noopener noreferrer"; node.append(a);
    } else node.append(t.ad);
  }
  // Durumu okur; arka arkaya gelen olaylarda yalnız son cevap yazılır.
  function read(body) {
    var no = ++reading;
    return fetch(url, body ? { method: "POST", headers: { "Content-Type": "application/json", "X-CSRF": csrf }, body: JSON.stringify(body) } : {})
      .then(function (r) { return r.json(); })
      .then(function (d) { if (d.hata) throw d.hata; if (lost) { lost = false; note(""); } if (no === reading) draw(d.calarlar); if (d.mesaj) note(d.mesaj, true); return true; })
      .catch(function (e) { note(typeof e === "string" ? e : T("Bota ulaşılamadı.", "Could not reach the bot.")); lost = !body; soon(body ? 150 : 5000); });
  }
  function soon(ms) { clearTimeout(timer); timer = setTimeout(read, ms || 150); }
  function note(text, ok) { message.textContent = text ? (ok ? "✅ " : "❌ ") + text : ""; message.classList.toggle("ok", !!ok); }
  // Şarkı ekleme satırı. Alanın `name`i yok: ayar formuna karışmaz.
  function adder(no) {
    var row = el("div", "calar-dugme"), input = el("input"), busy = false;
    input.type = "text"; input.maxLength = 300; input.placeholder = T("Şarkı, bağlantı ya da liste", "Song, link or playlist"); input.setAttribute("aria-label", T("Eklenecek şarkı", "Song to add"));
    var add = button(T("Ekle", "Add"), T("Şarkı ekle", "Add song"), function () {
      var text = input.value.trim();
      if (!text || busy) return;
      busy = add.disabled = true; note(""); add.textContent = T("Aranıyor…", "Searching…");
      read({ no: no, eylem: "ekle", deger: text }).then(function (ok) {
        busy = add.disabled = false; add.textContent = T("Ekle", "Add");
        if (ok) input.value = "";
      });
    });
    input.onkeydown = function (e) { if (e.key === "Enter") { e.preventDefault(); add.click(); } };
    row.append(input, add);
    return row;
  }
  function box(no) {
    var b = { el: el("div", "calar") }, p;
    function send(action, id, value) { note(""); read({ no: no, id: id || p.calan.id, eylem: action, deger: value }); }
    b.name = el("b", "calar-ad"); b.info = el("span", "note");
    b.bar = el("input"); b.bar.type = "range"; b.bar.step = 1; b.bar.setAttribute("aria-label", T("Şarkının neresinde", "Position in song"));
    b.bar.oninput = function () { b.seeking = true; b.tick(); };
    b.bar.onchange = function () { b.seeking = false; send("sar", null, Number(b.bar.value)); };
    b.time = el("span", "note calar-sure");
    b.pause = button("⏸", "", function () { send(p.durdu ? "devam" : "duraklat"); });
    b.volume = el("input"); b.volume.type = "range"; b.volume.max = 150; b.volume.step = 5;
    b.volume.setAttribute("aria-label", T("Ses seviyesi", "Volume"));
    b.level = el("span", "note calar-sure");
    b.volume.oninput = function () { b.dragging = true; b.level.textContent = "%" + b.volume.value; };
    b.volume.onchange = function () { b.dragging = false; send("ses", null, Number(b.volume.value)); };
    b.list = el("ol", "calar-sira"); b.count = el("h4");
    b.loop = button("🔁", T("Şarkıyı tekrarla", "Repeat song"), function () { send("dongu", null, !p.dongu); });
    b.mix = button("🔀", T("Sırayı karıştır", "Shuffle queue"), function () { send("karistir"); });
    var stop = button("⏹", T("Durdur ve kanaldan ayrıl", "Stop and leave"), function () {
      if (confirm(T("Müzik durdurulsun ve sıra silinsin mi?", "Stop the music and clear the queue?"))) send("durdur");
    });
    var row = el("div", "calar-dugme"), line = el("div", "calar-dugme"), sound = el("div", "calar-dugme calar-ses");
    sound.append("🔊", b.volume, b.level);
    row.append(b.pause, button("⏭", T("Geç", "Skip"), function () { send("gec"); }), stop, b.loop, b.mix, sound);
    line.append(b.bar, b.time);
    b.el.append(b.name, b.info, line, row, adder(no), b.count, b.list);
    b.tick = function () {
      var pos = p.konum + (p.durdu ? 0 : (Date.now() - b.at) / 1000 * p.hiz), total = p.calan.sure;
      if (total) pos = Math.min(pos, total);
      b.bar.hidden = !total; b.bar.max = Math.max(1, (total || 1) - 1);
      if (b.seeking) pos = Number(b.bar.value); else b.bar.value = pos;
      b.bar.setAttribute("aria-valuetext", clock(pos));
      b.time.textContent = clock(pos) + (total ? " / " + clock(total) : "");
    };
    b.update = function (next) {
      p = next; b.at = Date.now();
      title(b.name, p.calan);
      b.info.textContent = [no ? T("Yardımcı bot", "Helper bot") : "", p.kanal && "🔈 " + p.kanal, p.calan.isteyen && T("isteyen: ", "requested by ") + p.calan.isteyen, p.durdu && T("duraklatıldı", "paused")].filter(Boolean).join(" · ");
      b.pause.textContent = p.durdu ? "▶" : "⏸";
      b.pause.title = p.durdu ? T("Devam et", "Resume") : T("Duraklat", "Pause");
      b.pause.setAttribute("aria-label", b.pause.title);
      b.loop.setAttribute("aria-pressed", String(p.dongu)); b.mix.disabled = p.toplam < 2;
      if (!b.dragging) { b.volume.value = p.ses; b.level.textContent = "%" + p.ses; }
      var key = JSON.stringify(p.sira);
      if (key !== b.key) {
        b.key = key;
        b.list.replaceChildren.apply(b.list, p.sira.map(function (t) {
          var li = el("li"), name = el("span", "calar-ad");
          title(name, t);
          li.append(name, el("span", "note", [t.sure && clock(t.sure), t.isteyen].filter(Boolean).join(" · ")),
            button("▶", T("Şimdi çal: ", "Play now: ") + t.ad, function () { send("cal", t.id); }),
            button("✕", T("Sıradan çıkar: ", "Remove: ") + t.ad, function () { send("cikar", t.id); }));
          return li;
        }));
      }
      b.count.textContent = p.toplam ? T("Sırada ", "Up next: ") + p.toplam + T(" şarkı", "") + (p.toplam > p.sira.length ? T(" (ilk ", " (first ") + p.sira.length + ")" : "") : T("Sırada şarkı yok", "Queue is empty");
      b.tick();
    };
    return b;
  }
  function draw(players) {
    var keep = players.map(function (p) {
      var b = boxes[p.no] || box(p.no);
      b.update(p);
      return [p.no, b];
    });
    boxes = {};
    keep.forEach(function (k) { boxes[k[0]] = k[1]; });
    // Yerleşim yalnız çalar gelince/gidince yeniden kurulur (odak kaybolmasın).
    if (shown !== Object.keys(boxes).join()) {
      shown = Object.keys(boxes).join();
      root.replaceChildren.apply(root, keep.map(function (k) { return k[1].el; }).concat(keep.length ? [] : [empty, starter], [message]));
    }
  }
  var message = el("p", "calar-hata"), empty = el("p", "note", T("Şu an müzik çalmıyor. Discord'da bir ses kanalına gir, sonra buradan şarkı ekle ya da /çal yaz.", "No music is playing. Join a voice channel in Discord, then add a song here or use /çal.")), starter = adder(0);
  message.setAttribute("role", "status");
  document.addEventListener("ax:canli", function (e) {
    var ev = e.detail;
    if (ev.type === "baglandi" || (ev.type === "music_change" && ev.data.guild_id === guild)) soon();
  });
  setInterval(function () { if (!document.hidden) Object.keys(boxes).forEach(function (no) { boxes[no].tick(); }); }, 1000);
  root.replaceChildren(message);
  read();
})();

// ---- Kenar çubuğundaki "Gelen kutusu" rozeti: kayıt gelince ya da kapanınca sayı yeniden okunur (bkz. inbox.rs).
(function () {
  var badge = document.getElementById("bekleyen"), timer = 0;
  if (!badge) return;
  var guild = badge.getAttribute("data-guild");
  document.addEventListener("ax:canli", function (e) {
    var ev = e.detail;
    if (ev.type !== "baglandi" && !(ev.type === "inbox" && ev.data.guild_id === guild)) return;
    clearTimeout(timer);
    timer = setTimeout(function () {
      fetch("/panel/sunucu/" + guild + "/gelen-kutusu/sayi", { credentials: "same-origin", cache: "no-store" })
        .then(function (r) { return r.ok ? r.text() : "?"; })
        .then(function (text) { if (/^(\d+\+?)?$/.test(text)) badge.textContent = text; })
        .catch(function () {});
    }, 400);
  });
})();

// ---- Yetkili gelen kutusu: karar sayfa yenilenmeden gönderilir, yeni kayıt gelince liste yeniden okunur (bkz. inbox.rs).
(function () {
  var root = document.getElementById("gelen"), result = document.getElementById("gelen-sonuc");
  if (!root) return;
  var en = document.documentElement.lang === "en", timer = 0, reading = 0;
  function say(text) {
    var box = document.createElement("div");
    box.className = "flash err"; box.textContent = "❌ " + text;
    result.replaceChildren(box);
  }
  // `form.id` olmaz: formun "id" adlı gizli alanı onu gölgeler.
  function key(input) { return input.form.getAttribute("id"); }
  // Listeyi değiştirir; yazılmakta olan sebepler ve imleç yerinde kalır.
  function swap(next) {
    var typed = {}, active = document.activeElement, focus = root.contains(active) && active.name === "sebep" ? key(active) : "", caret = focus && active.selectionStart;
    root.querySelectorAll("input[name=sebep]").forEach(function (i) { typed[key(i)] = i.value; });
    root.replaceChildren.apply(root, Array.from(next.childNodes));
    root.querySelectorAll("input[name=sebep]").forEach(function (i) {
      if (typed[key(i)]) i.value = typed[key(i)];
      if (focus && key(i) === focus) { i.focus({ preventScroll: true }); i.setSelectionRange(caret, caret); }
    });
  }
  function load(body) {
    var no = ++reading;
    return fetch(location.pathname, body ? { method: "POST", body: body, credentials: "same-origin" } : { credentials: "same-origin" })
      .then(function (r) { if (!r.ok) throw r.status; return r.text(); })
      .then(function (html) {
        var page = new DOMParser().parseFromString(html, "text/html"), next = page.getElementById("gelen");
        if (!next) throw 401;
        if (no === reading) swap(next);
        if (body) result.replaceChildren.apply(result, Array.from(page.getElementById("gelen-sonuc").childNodes));
      });
  }
  function soon() {
    clearTimeout(timer);
    timer = setTimeout(function () { load().catch(function () {}); }, 400);
  }
  root.addEventListener("submit", function (e) {
    e.preventDefault();
    var form = e.target, body = new URLSearchParams(new FormData(form));
    if (e.submitter) body.set(e.submitter.name, e.submitter.value);
    // Karar DM gönderilene kadar sürebilir; bu sırada öbür kartlar kullanılabilir.
    form.inert = true; form.setAttribute("aria-busy", "true");
    load(body).catch(function (status) {
      form.inert = false; form.removeAttribute("aria-busy");
      say(status === 401 ? (en ? "You are signed out. Type /panel in Discord to sign in again." : "Oturumun kapanmış. Discord'da /panel yazıp yeniden giriş yap.")
        : (en ? "Could not reach the bot; reload the page and check before trying again." : "Bota ulaşılamadı; tekrar denemeden önce sayfayı yenileyip kontrol et."));
    });
  });
  document.addEventListener("ax:canli", function (e) {
    var ev = e.detail;
    if (ev.type === "baglandi" || (ev.type === "inbox" && ev.data.guild_id === root.getAttribute("data-guild"))) soon();
  });
})();
