// The Releasing card's TestFlight part (docs/specs/testflight-setup-card.md): what a build needs of this Mac and its
// projects, each ticked or with its fix. Read only; it shows nothing on a computer that is not a Mac.
(function () {
  "use strict";
  var RT = window.RT, h = RT.h;
  var $ = function (id) { return document.getElementById(id); };

  function show(c) {
    $("testflightPart").hidden = !c.mac;
    if (!c.mac) return;
    $("testflightSummary").textContent = c.summary;
    var list = $("testflightLines");
    list.textContent = "";
    c.lines.forEach(function (l) {
      list.append(h("li", l.ok ? "ok" : "bad", (l.ok ? "\u2713 " : "\u2717 ") + l.text + (l.fix ? ": " + l.fix : "")));
    });
  }

  function load() {
    RT.api("/api/testflight").then(show).catch(function () { $("testflightPart").hidden = true; });
  }

  RT.testflight = { load: load, show: show };
})();
