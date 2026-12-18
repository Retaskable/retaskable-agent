// The trust level (agent-settings.md section 3): how far this computer trusts a project's new or changed commands. Built
// with h(), never markup. RT.trust.init(save) builds the group into #trustMount; RT.trust.show(settings) sets it from
// the page's settings. A variable that sets it (RETASKABLE_TRUST) greys it out through the page's ENV_GROUPS.
(function () {
  "use strict";
  var RT = window.RT, $ = RT.$, h = RT.h;
  var WHAT = {
    full: "A new or changed command of your projects runs at once, without asking.",
    guarded: "A new or changed command is checked by Claude first: it runs if every command looks safe, otherwise it waits for you.",
    ask: "A new or changed command waits for you to approve it, every time."
  };

  function paint() { $("trustWhat").textContent = WHAT[$("trust").value] || ""; }

  function init(save) {
    var select = h("select");
    select.id = "trust";
    [["full", "Full auto"], ["guarded", "Guarded auto"], ["ask", "Ask each time"]].forEach(function (o) {
      var opt = h("option", "", o[1]);
      opt.value = o[0];
      select.append(opt);
    });
    var label = h("label", "", "Trust level for your projects' commands");
    label.htmlFor = "trust";
    var what = h("p", "hint");
    what.id = "trustWhat";
    var hint = h("p", "hint");
    hint.id = "trustHint";
    hint.hidden = true;
    var button = h("button", "btn save", "Save");
    button.type = "button";
    button.id = "saveTrust";
    var group = h("div", "field group", label, select, what, hint, button);
    group.id = "trustGroup";
    $("trustMount").replaceWith(group);
    select.addEventListener("change", paint);
    button.addEventListener("click", function () { save({ trust: select.value }); });
  }

  function show(s) {
    $("trust").value = s.trust || "guarded";
    paint();
  }

  RT.trust = { init: init, show: show };
})();
