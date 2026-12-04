// BPM Grid: AE のタイムラインに拍と小節の線を重ねる。
// このファイルと同じフォルダの "BPM Grid Assets/BPMGrid.dll" を読み込む。
// ScriptUI Panels に置けばドッキングできる。
#target aftereffects
(function (host) {
    var DLL_NAME = "BPMGrid.dll";
    var root = File($.fileName).parent;
    var dll = File(root.fsName + "/BPM Grid Assets/" + DLL_NAME);
    var docked = host instanceof Panel;

    // 最後に表示できた設定は AE の環境設定に残し、AE を再起動しても引き継ぐ
    var SECTION = "BPMGrid";
    function loadSetting(key, fallback) {
        try {
            if (app.settings.haveSetting(SECTION, key)) return app.settings.getSetting(SECTION, key);
        } catch (e) {}
        return fallback;
    }
    function saveSettings() {
        try {
            app.settings.saveSetting(SECTION, "bpm", s.bpm);
            app.settings.saveSetting(SECTION, "meter", s.meter);
            app.settings.saveSetting(SECTION, "offset", s.offset);
            app.preferences.saveToDisk();
        } catch (e) {}
    }

    // パネルを開き直しても設定と表示状態を引き継ぐ
    var s = $.global.__aeBpmGridX;
    if (!s) {
        s = {
            lib: null, libPath: null, ui: null, enabled: false,
            bpm: loadSetting("bpm", "120"), meter: loadSetting("meter", "4"), offset: loadSetting("offset", "0")
        };
        $.global.__aeBpmGridX = s;
    }
    if (!docked && s.ui instanceof Window && s.ui.visible) {
        s.ui.show();
        return;
    }
    var resume = s.enabled;
    if (s.ui instanceof Window && s.ui.visible) s.ui.close();
    if (s.lib && s.libPath !== dll.fsName) {
        try { s.lib.grid("off"); } catch (e) {}
        s.lib = null;
    }

    var ui = docked ? host : new Window("palette", "BPM Grid", undefined, { resizeable: true });
    s.ui = ui;
    ui.orientation = "column";
    ui.alignChildren = ["fill", "top"];

    var row1 = ui.add("group");
    row1.add("statictext", undefined, "BPM");
    var bpm = row1.add("edittext", undefined, s.bpm);
    bpm.characters = 6;
    row1.add("statictext", undefined, "拍子");
    var meter = row1.add("edittext", undefined, s.meter);
    meter.characters = 3;

    var row2 = ui.add("group");
    row2.add("statictext", undefined, "1拍目 (秒)");
    var offset = row2.add("edittext", undefined, s.offset);
    offset.characters = 9;
    var fromCti = row2.add("button", undefined, "再生ヘッド");
    fromCti.helpTip = "コンポの再生ヘッドの時刻を 1 拍目にする";

    var row3 = ui.add("group");
    var showBtn = row3.add("button", undefined, "表示");
    var hideBtn = row3.add("button", undefined, "非表示");

    var msg = ui.add("statictext", undefined, "", { multiline: true });
    msg.preferredSize = [220, 32];

    function call(cmd) {
        if (!s.lib) {
            if (!dll.exists) throw Error(DLL_NAME + " が見つからない: " + dll.fsName);
            s.lib = new ExternalObject("lib:" + dll.fsName);
            s.libPath = dll.fsName;
        }
        return s.lib.grid(cmd);
    }

    function num(field, lo, hi, integer) {
        var t = field.text.replace(/^\s+|\s+$/g, "");
        if (!/^[+-]?(\d+\.?\d*|\.\d+)$/.test(t)) return null;
        var v = Number(t);
        if (!isFinite(v) || v < lo || v > hi) return null;
        if (integer && Math.floor(v) !== v) return null;
        return v;
    }

    var STATES = {
        "visible": "表示中",
        "no-view": "表示中 (タイムラインが見えていない)",
        "hidden": "表示中 (AE が最小化されている)"
    };

    function show() {
        var b = num(bpm, 1, 999, false), m = num(meter, 1, 32, true), o = num(offset, -100000, 100000, false);
        if (b === null) { msg.text = "BPM は 1〜999"; return; }
        if (m === null) { msg.text = "拍子は 1〜32 の整数"; return; }
        if (o === null) { msg.text = "1拍目は ±100000 秒以内"; return; }
        try {
            var r = call([b, m, o].join(","));
            if (r === "unsupported") {
                msg.text = "この AE では動かない (" + call("diag") + ")";
                return;
            }
            if (!STATES.hasOwnProperty(r)) {
                call("off");
                s.enabled = false;
                msg.text = "表示できなかった (" + r + ")";
                return;
            }
            s.enabled = true;
            s.bpm = bpm.text; s.meter = meter.text; s.offset = offset.text;
            saveSettings();
            msg.text = STATES[r];
        } catch (e) {
            msg.text = e.toString();
        }
    }

    function hide() {
        try {
            if (s.lib) call("off");
        } catch (e) {
            msg.text = e.toString();
            return;
        }
        s.enabled = false;
        msg.text = "非表示";
    }

    fromCti.onClick = function () {
        var comp = app.project && app.project.activeItem;
        if (!(comp instanceof CompItem)) { msg.text = "コンポを開いてから押す"; return; }
        offset.text = String(Number(comp.time.toFixed(6)));
        if (s.enabled) show();
    };
    showBtn.onClick = show;
    hideBtn.onClick = hide;
    bpm.onChange = meter.onChange = offset.onChange = function () { if (s.enabled) show(); };
    ui.onClose = function () {
        if (s.ui === ui) { hide(); s.ui = null; }
    };
    ui.onResizing = ui.onResize = function () { this.layout.resize(); };

    msg.text = "非表示";
    ui.layout.layout(true);
    if (docked) ui.layout.resize();
    if (ui instanceof Window) { ui.center(); ui.show(); }
    if (resume) show();
})(this);
