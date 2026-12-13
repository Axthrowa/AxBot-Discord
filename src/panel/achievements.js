// Başarım sayfaları: arama ve sıralama (sayfa yenilenmeden).
(function () {
  var grid = document.querySelector('.mx-grid');
  var q = document.getElementById('mx-q');
  var sort = document.getElementById('mx-sort');
  if (!grid || !q || !sort) return;
  var cards = Array.prototype.slice.call(grid.children);
  var fold = function (s) { return s.toLocaleLowerCase('tr'); };
  var num = function (el, key) { return parseFloat(el.dataset[key] || '0'); };
  function apply() {
    var term = fold(q.value.trim());
    var by = sort.value;
    var list = cards.slice();
    if (by === 'ad') list.sort(function (a, b) { return a.dataset.name.localeCompare(b.dataset.name, 'tr'); });
    else if (by === 'nadir') list.sort(function (a, b) { return num(a, 'rate') - num(b, 'rate'); });
    else if (by === 'yaygin') list.sort(function (a, b) { return num(b, 'rate') - num(a, 'rate'); });
    else if (by === 'ilerleme') list.sort(function (a, b) { return num(b, 'progress') - num(a, 'progress'); });
    else list.sort(function (a, b) { return num(a, 'order') - num(b, 'order'); });
    list.forEach(function (el) {
      el.hidden = term !== '' && fold(el.dataset.name).indexOf(term) === -1;
      grid.appendChild(el);
    });
  }
  q.addEventListener('input', apply);
  sort.addEventListener('change', apply);
})();
