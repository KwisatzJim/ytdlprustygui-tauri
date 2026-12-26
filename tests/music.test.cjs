const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const path = "/library/<source>.mp3";
const fields = {
  title: "Song", artist: "Original artist", album: "", album_artist: "",
  year: "", disc: "", track: "",
};
const candidate = {
  fields: { ...fields, artist: "New artist", album: "<Album>", track: "3", year: "2025" },
  release_id: "release", recording_id: "recording", reason: "Title and duration agree", confident: true,
};
const snapshot = { fields, has_art: false, digest: "digest", duration: 183 };
const cover = "data:image/jpeg;base64,/9j/2Q==";

function setup(overrides = {}) {
  const calls = [];
  const controls = new Map();
  const preferences = [];
  const responses = {
    acoustid_status: () => "empty",
    acoustid_save: () => {},
    acoustid_forget: () => {},
    music_recent: () => [{ path, timestamp_ms: 1 }],
    music_pending: () => [],
    music_tagged: () => [],
    music_restore: () => {},
    music_dismiss: () => {},
    music_pick: () => [path],
    music_inspect: () => snapshot,
    music_tools: () => true,
    music_lookup: () => ({ candidates: [candidate], warnings: [] }),
    music_art: () => cover,
    music_apply: () => "/backup.mp3",
    "plugin:dialog|message": () => "Cancel",
    ...overrides,
  };
  function element(id) {
    if (!controls.has(id)) controls.set(id, {
      id, value: "", innerHTML: "", textContent: "", checked: false, listeners: {},
      addEventListener(type, listener) { this.listeners[type] = listener; },
      focus() { this.focused = true; },
      appendChild(child) { this.child = child; },
      querySelectorAll() { return []; },
    });
    return controls.get(id);
  }
  const context = vm.createContext({
    window: {},
    document: { getElementById: element, createElement: (tag) => ({ tag }) },
    saveConfig: (config) => preferences.push(config),
    invoke: async (command, args) => {
      calls.push({ command, args });
      return responses[command](args);
    },
  });
  const main = fs.readFileSync("frontend/main.js", "utf8");
  vm.runInContext(main.match(/function escapeHtml\(value\) \{[\s\S]*?\n\}/)[0], context);
  vm.runInContext(fs.readFileSync("frontend/music.js", "utf8"), context);
  const music = context.window.musicView;
  music.setup();
  const control = (name) => element("music-" + name);
  const fire = (name, type = "click") => control(name).listeners[type]({
    target: control(name), preventDefault() {},
  });
  const restore = (id) => control("tagged-list").listeners.click({
    target: { closest: () => ({ dataset: { restore: id } }) },
  });
  const records = (command) => calls.filter((call) => call.command === command).map((call) => call.args);
  return { control, fire, restore, records, music, preferences };
}

test("the music tab is keyboard-accessible and all controls exist once", () => {
  const html = fs.readFileSync("frontend/index.html", "utf8");
  assert.match(html, /role="tab"[^>]*aria-controls="music-panel" data-tab="music-panel"/);
  assert.match(html, /id="music-key" type="password" autocomplete="off"/);
  assert.match(html, /id="music-user-key" type="password" autocomplete="off"/);
  assert.ok(html.indexOf('id="music-acoustid"') < html.indexOf('id="music-workspace"'));
  assert.match(html, /<summary>Automatically Tagged/);
  assert.ok(html.indexOf('id="music-tagged"') < html.indexOf('id="music-workspace"'));
  const ids = [...html.matchAll(/id="(music-[^"]+)"/g)].map((item) => item[1]);
  assert.equal(new Set(ids).size, ids.length);
  assert.match(html, /<script src="music.js"><\/script>/);
});

test("existing files show escaped current and proposed tags and require approval before writes", async () => {
  const app = setup();
  await app.music.show();
  assert.match(app.control("list").innerHTML, /&lt;source&gt;/);
  assert.equal(app.control("title").value, "Song");
  assert.equal(app.records("music_lookup").length, 0);
  await app.fire("search", "submit");
  assert.equal(app.control("match").value, "0");
  assert.match(app.control("values").innerHTML, /&lt;Album&gt;/);
  assert.equal(app.control("artwork").child.src, cover);
  await app.fire("replace");
  assert.equal(app.records("music_apply").length, 0);
  assert.match(app.records("plugin:dialog|message")[0].message, /Original artist → New artist/);
});

test("fill keeps existing tags and respects the art checkbox, corrections require separate approval", async () => {
  for (const overwrite of [false, true]) {
    const app = setup({ "plugin:dialog|message": ({ title }) => title });
    await app.music.show();
    await app.fire("search", "submit");
    app.control("art").checked = false;
    app.fire("art", "change");
    await app.fire(overwrite ? "replace" : "fill");
    const [write] = app.records("music_apply");
    assert.equal(write.overwrite, overwrite);
    assert.equal(write.artwork, false);
    assert.equal(write.digest, snapshot.digest);
    assert.equal(write.path, path);
    assert.equal(write.candidate, candidate);
    assert.match(app.control("status").textContent, /Backup saved at \/backup.mp3/);
    assert.equal(app.control("result").hidden, true);
  }
});

test("ambiguous results require a selection, and editing the search invalidates an old match", async () => {
  const app = setup({
    music_lookup: () => ({ candidates: [{ ...candidate, confident: false }], warnings: [] }),
    music_inspect: () => ({ ...snapshot, has_art: true }),
  });
  await app.music.show();
  await app.fire("search", "submit");
  assert.equal(app.control("match").value, "");
  assert.equal(app.control("fill").disabled, true);
  await app.fire("fill");
  assert.equal(app.records("plugin:dialog|message").length, 0);
  app.control("match").value = "0";
  await app.fire("match", "change");
  assert.equal(app.control("fill").disabled, false);
  assert.equal(app.control("include-art").hidden, true);
  app.control("title").value = "New title";
  app.fire("title", "input");
  assert.equal(app.control("result").hidden, true);
  assert.equal(app.control("fill").disabled, true);
  await app.fire("search", "submit");
  assert.equal(app.records("music_lookup")[1].query.title, "New title");
});

test("a late artwork response cannot affect a different match", async () => {
  let respond;
  const app = setup({
    music_lookup: () => ({ candidates: [
      { ...candidate, confident: false }, { ...candidate, confident: false, release_id: "second" },
    ], warnings: [] }),
    music_art: ({ releaseId }) => releaseId === "release" ? new Promise((resolve) => { respond = resolve; }) : null,
  });
  await app.music.show();
  await app.fire("search", "submit");
  app.control("match").value = "0";
  const first = app.fire("match", "change");
  app.control("match").value = "1";
  await app.fire("match", "change");
  respond(cover);
  await first;
  assert.equal(app.control("include-art").hidden, true);
  assert.match(app.control("art-note").textContent, /No cover art/);
});

test("fill skips cover art that belongs to a different album", async () => {
  const app = setup({
    music_inspect: () => ({ ...snapshot, fields: { ...fields, album: "Existing album" } }),
    "plugin:dialog|message": ({ title }) => title,
  });
  await app.music.show();
  await app.fire("search", "submit");
  assert.match(app.control("art-note").textContent, /correct the album tag/);
  await app.fire("fill");
  assert.equal(app.records("music_apply")[0].artwork, false);
  assert.doesNotMatch(app.records("plugin:dialog|message")[0].message, /Add cover art/);
});

test("manual AcoustID identification uses the session key and never puts it in settings", async () => {
  const app = setup();
  await app.music.show();
  await app.fire("fingerprint");
  assert.equal(app.records("music_lookup").length, 0);
  assert.equal(app.control("key").focused, true);
  app.control("key").value = "client-key";
  await app.fire("fingerprint");
  assert.equal(app.records("music_lookup").length, 0);
  assert.equal(app.control("user-key").focused, true);
  assert.match(app.control("status").textContent, /AcoustID user key/);
  app.control("user-key").value = " user-key ";
  await app.fire("fingerprint");
  await app.fire("search", "submit");
  const calls = app.records("music_lookup");
  assert.deepEqual(calls.map((args) => args.apiKey), ["client-key", ""]);
  assert.deepEqual(calls.map((args) => args.userKey), ["user-key", ""]);
  assert.ok(calls.every(({ useSavedKey, useSavedUserKey }) => !useSavedKey && !useSavedUserKey));
  app.control("auto").checked = true;
  app.fire("auto", "change");
  assert.equal(JSON.stringify(app.preferences), '[{"auto_music_lookup":true}]');
});

test("save and replace the Keychain entry before choosing any MP3", async () => {
  const app = setup({ music_recent: () => [] });
  await app.music.show();
  assert.equal(app.control("workspace").hidden, true);
  assert.equal(app.control("key-save").disabled, true);
  for (const value of ["  test-first  ", "test-second"]) {
    app.control("key").value = value;
    app.fire("key", "input");
    assert.equal(app.control("key-save").disabled, false);
    await app.fire("key-save");
    assert.equal(app.control("key").value, "");
    assert.equal(app.control("key-save").disabled, true);
    assert.equal(app.control("key-save").textContent, "Replace saved key");
    assert.equal(app.control("key-forget").hidden, false);
    assert.match(app.control("key-status").textContent, /saved in macOS Keychain/);
  }
  assert.deepEqual(app.records("acoustid_save").map(({ apiKey }) => apiKey), ["test-first", "test-second"]);
  assert.equal(app.preferences.length, 0);
});

test("a fresh session uses the saved key only for sound lookup with an empty field", async () => {
  const app = setup({ acoustid_status: () => "saved" });
  await app.music.show();
  assert.equal(app.control("key").value, "");
  await app.fire("fingerprint");
  await app.fire("search", "submit");
  app.control("key").value = "session-override";
  await app.fire("fingerprint");
  const calls = app.records("music_lookup");
  assert.deepEqual(calls.map(({ apiKey }) => apiKey), ["", "", "session-override"]);
  assert.deepEqual(calls.map(({ useSavedKey }) => useSavedKey), [true, false, false]);
  assert.deepEqual(calls.map(({ userKey }) => userKey), ["", "", ""]);
  assert.deepEqual(calls.map(({ useSavedUserKey }) => useSavedUserKey), [true, false, true]);
  assert.equal(app.records("acoustid_save").length, 0);
});

test("a saved application key works with an independent user key and session overrides", async () => {
  const app = setup({
    acoustid_status: ({ user }) => user ? "empty" : "saved",
    "plugin:dialog|message": () => "Forget key",
  });
  await app.music.show();
  await app.fire("fingerprint");
  assert.equal(app.control("user-key").focused, true);
  assert.equal(app.records("music_lookup").length, 0);
  app.control("user-key").value = "session-user";
  await app.fire("fingerprint");
  const lookup = app.records("music_lookup")[0];
  assert.equal(lookup.useSavedKey, true);
  assert.equal(lookup.apiKey, "");
  assert.equal(lookup.userKey, "session-user");
  assert.equal(lookup.useSavedUserKey, false);

  await app.fire("user-key-save");
  assert.equal(app.records("acoustid_save")[0].user, true);
  assert.equal(app.records("acoustid_save")[0].apiKey, "session-user");
  assert.equal(app.control("user-key").value, "");
  assert.equal(app.control("user-key-forget").hidden, false);
  app.control("key").value = "session-app";
  await app.fire("user-key-forget");
  assert.equal(app.records("acoustid_forget")[0].user, true);
  assert.equal(app.control("key").value, "session-app");
  assert.equal(app.control("key-forget").hidden, false);
  assert.equal(app.control("user-key-forget").hidden, true);
  assert.equal(app.preferences.length, 0);
});

test("forget requires confirmation and clears the current key only after success", async () => {
  let answer = "Cancel";
  const app = setup({
    acoustid_status: () => "saved",
    "plugin:dialog|message": () => answer,
  });
  await app.music.show();
  app.control("key").value = "temporary";
  await app.fire("key-forget");
  assert.equal(app.records("acoustid_forget").length, 0);
  assert.equal(app.control("key").value, "temporary");
  answer = "Forget key";
  await app.fire("key-forget");
  assert.equal(app.records("acoustid_forget").length, 1);
  assert.equal(app.control("key").value, "");
  assert.equal(app.control("key-forget").hidden, true);
  await app.fire("fingerprint");
  assert.equal(app.records("music_lookup").length, 0);
});

test("a failed save retains the session key without echoing it in the error", async () => {
  const app = setup({ acoustid_save: () => { throw Error("test-input"); } });
  await app.music.show();
  app.control("key").value = "test-input";
  app.fire("key", "input");
  await app.fire("key-save");
  assert.match(app.control("key-status").textContent, /Could not save/);
  assert.doesNotMatch(app.control("key-status").textContent, /test-input/);
  assert.equal(app.control("key").value, "test-input");
  app.control("user-key").value = "test-user";
  await app.fire("fingerprint");
  assert.equal(app.records("music_lookup")[0].apiKey, "test-input");
});

test("session lookup works with unavailable Keychain or an unsupported platform", async () => {
  for (const status of [() => "unsupported", () => { throw Error("Unavailable"); }]) {
    const app = setup({ acoustid_status: status });
    await app.music.show();
    assert.equal(app.control("key-save").hidden, true);
    assert.equal(app.control("key-forget").hidden, true);
    app.control("key").value = "test-session";
    app.control("user-key").value = "test-user";
    await app.fire("fingerprint");
    assert.equal(app.records("music_lookup")[0].apiKey, "test-session");
    assert.equal(app.records("music_lookup")[0].useSavedKey, false);
    assert.equal(app.records("music_lookup")[0].userKey, "test-user");
    assert.equal(app.records("music_lookup")[0].useSavedUserKey, false);
  }
});

test("automatic lookup only searches fresh MP3s in sequence and never writes tags", async () => {
  const recent = [{ path, timestamp_ms: 1 }];
  const app = setup({ music_recent: () => recent, acoustid_status: () => "saved" });
  await app.music.show();
  app.music.loadPreferences({});
  await app.music.beforeDownload();
  await app.music.afterDownload();
  assert.equal(app.records("music_lookup").length, 0);
  app.music.loadPreferences({ auto_music_lookup: true });
  await app.music.beforeDownload();
  recent.unshift({ path: "/library/new.mp3", timestamp_ms: 2 }, { path: "/library/newer.mp3", timestamp_ms: 3 });
  await app.music.afterDownload();
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(app.records("music_lookup").map((args) => args.path), ["/library/new.mp3", "/library/newer.mp3"]);
  assert.ok(app.records("music_lookup").every(({ apiKey, useSavedKey }) => !apiKey && !useSavedKey));
  assert.equal(app.records("music_apply").length, 0);
  assert.equal(app.records("plugin:dialog|message").length, 0);
});

test("a changed file can be inspected again and a reused download path gets its own lookup", async () => {
  let digest = "first";
  let recent = [{ path, timestamp_ms: 1 }];
  const app = setup({
    music_inspect: () => ({ ...snapshot, digest }),
    music_recent: () => recent,
  });
  await app.music.show();
  await app.fire("search", "submit");
  digest = "second";
  await app.fire("refresh");
  assert.equal(app.control("result").hidden, true);
  await app.fire("search", "submit");
  assert.equal(app.records("music_lookup").at(-1).digest, "second");
  app.music.loadPreferences({ auto_music_lookup: true });
  await app.music.beforeDownload();
  digest = "third";
  recent = [{ path, timestamp_ms: 2 }];
  await app.music.afterDownload();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(app.records("music_lookup").at(-1).digest, "third");
});

test("conflicting MusicBrainz IDs require explicit correction and retain matching dates and totals", async () => {
  const app = setup({
    music_inspect: () => ({
      ...snapshot, fields: { ...candidate.fields, year: "2025-05-11", track: "03/12" },
      release_id: "existing-release", recording_id: candidate.recording_id,
    }),
    "plugin:dialog|message": ({ title }) => title,
  });
  await app.music.show();
  await app.fire("search", "submit");
  assert.match(app.control("values").innerHTML, /existing-release/);
  assert.match(app.control("match").innerHTML, /release/);
  assert.equal(app.control("fill").disabled, true);
  assert.equal(app.control("replace").disabled, false);
  await app.fire("replace");
  const message = app.records("plugin:dialog|message")[0].message;
  assert.match(message, /existing-release → release/);
  assert.doesNotMatch(message, /2025-05-11|3\/12/);
});

test("search suggestions use ordinary filenames or source titles without treating a playlist as an album", async () => {
  const app = setup({
    music_recent: () => [],
    music_pick: () => ["/library/02 - Correct name.mp3"],
    music_inspect: () => ({ ...snapshot, fields: { ...fields, title: "", artist: "" } }),
  });
  await app.music.show();
  await app.fire("add");
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(app.control("title").value, "Correct name");
  const recent = setup({
    music_recent: () => [{ path, title: "Track", channel: "Artist", playlist: "Mixed playlist" }],
    music_inspect: () => ({ ...snapshot, fields: { ...fields, title: "", artist: "" } }),
  });
  await recent.music.show();
  assert.equal(recent.control("title").value, "Track");
  assert.equal(recent.control("artist").value, "Artist");
  assert.equal(recent.control("album").value, "");
});

test("Identify waits for the saved key status before offering a lookup", async () => {
  let ready;
  const status = new Promise((resolve) => { ready = resolve; });
  const app = setup({ acoustid_status: () => status });
  const opening = app.music.show();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(app.control("fingerprint").disabled, true);
  await app.fire("fingerprint");
  assert.equal(app.records("music_lookup").length, 0);
  ready("saved");
  await opening;
  assert.equal(app.control("fingerprint").disabled, false);
  await app.fire("fingerprint");
  assert.equal(app.records("music_lookup")[0].useSavedKey, true);
});

test("automatic tagging is opt-in, takes priority over text lookup and keeps keys out of preferences", async () => {
  const app = setup();
  const { music, control, fire } = app;
  music.loadPreferences({ auto_music_lookup: true });
  assert.equal(control("auto-tag").checked, false);
  control("key").value = " temporary-key ";
  control("user-key").value = " temporary-user ";
  control("auto-tag").checked = true;
  fire("auto-tag", "change");
  assert.equal(control("auto").disabled, true);
  assert.equal(JSON.stringify(app.preferences), '[{"auto_music_tag":true}]');
  const options = await music.beforeDownload();
  assert.equal(options.autoMusicTag, true);
  assert.equal(options.musicSessionKey, "temporary-key");
  assert.equal(options.musicSessionUserKey, "temporary-user");
  assert.equal(app.records("music_recent").length, 0);
  assert.equal(app.records("music_lookup").length, 0);
  control("auto-tag").checked = false;
  fire("auto-tag", "change");
  assert.equal(control("auto").disabled, false);
  assert.equal(control("auto").checked, true);
  assert.equal(await music.beforeDownload(), undefined);
});

test("mixed playlist results count only unresolved files and allow reviewing a saved tag", async () => {
  const app = setup({ acoustid_status: () => "saved" });
  const { music, control, fire, records } = app;
  const success = "/library/tagged.mp3";
  control("panel").hidden = true;
  music.loadPreferences({ auto_music_tag: true });
  await music.beforeDownload();
  music.downloadResult({ path: success, state: "working", message: "Checking" });
  assert.match(control("progress").textContent, /Checking tagged.mp3/);
  music.downloadResult({ path: success, state: "tagged", message: "Tagged" });
  music.downloadResult({ path, state: "review", message: "Choose the release" });
  music.downloadResult({ path, state: "review", message: "Multiple releases" });
  assert.equal(control("count").textContent, "1");
  assert.match(control("progress").textContent, /1 tagged · 1 flagged for review/);
  assert.equal(records("music_inspect").length, 0);
  control("panel").hidden = false;
  await music.show();
  assert.doesNotMatch(control("list").innerHTML, /tagged.mp3/);
  assert.equal(control("review-reason").textContent, "Multiple releases");
  assert.equal(control("fingerprint").disabled, false);
  await fire("fingerprint");
  assert.equal(records("music_lookup")[0].useSavedKey, true);
  assert.equal(records("music_apply").length, 0);
  control("all").checked = true;
  fire("all", "change");
  assert.match(control("list").innerHTML, /tagged.mp3/);
  assert.match(control("list").innerHTML, /Saved/);
});

test("saved reviews survive restart and remain until a manual write or dismissal succeeds", async () => {
  let fail = true;
  const second = "/library/missing.mp3";
  const app = setup({
    music_pending: () => [
      { path, state: "review", message: "Multiple matches" },
      { path: second, state: "review", message: "No matching recording" },
    ],
    music_dismiss: () => { if (fail) throw Error("Storage unavailable"); },
    music_inspect: (args) => {
      if (args.path === second) throw Error("File unavailable");
      return snapshot;
    },
    "plugin:dialog|message": ({ title }) => title,
  });
  await app.music.show();
  assert.equal(app.control("count").textContent, "2");
  await app.fire("search", "submit");
  await app.fire("replace");
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(app.control("count").textContent, "1");
  assert.equal(app.control("file").textContent, second);
  await app.fire("dismiss");
  assert.equal(app.control("count").textContent, "1");
  assert.match(app.control("status").textContent, /Storage unavailable/);
  fail = false;
  await app.fire("dismiss");
  assert.equal(app.control("count").hidden, true);
  assert.equal(app.records("music_dismiss")[1].path, second);
  assert.equal(app.records("music_apply").length, 1);
});

test("a late startup response cannot restore a review after the same path was tagged", async () => {
  let restore;
  const pending = new Promise((resolve) => { restore = resolve; });
  const app = setup({ music_pending: () => pending });
  app.music.loadPreferences({ auto_music_tag: true });
  const opening = app.music.show();
  app.music.downloadResult({ path, state: "tagged", message: "Tagged" });
  restore([{ path, state: "review", message: "Old review" }]);
  await opening;
  assert.equal(app.control("count").hidden, true);
  assert.equal(app.control("workspace").hidden, true);
  assert.equal(app.records("music_apply").length, 0);
});

const taggedEntry = {
  id: "entry-1", path, fields: candidate.fields, reason: "Fingerprint <match>",
  backup: "/library/.rusty-original-test.bak", timestamp_ms: 1760000000000,
};

test("the automatic tag list loads on startup and escapes matches, paths and explanations", async () => {
  const app = setup({ music_tagged: () => [taggedEntry] });
  await app.music.show();
  assert.equal(app.control("tagged-count").textContent, "(1)");
  const html = app.control("tagged-list").innerHTML;
  assert.match(html, /Song.*New artist/);
  assert.match(html, /&lt;Album&gt; · 2025 · Track 3/);
  assert.match(html, /Fingerprint &lt;match&gt;/);
  assert.match(html, /&lt;source&gt;.mp3/);
  assert.match(html, /<time>.+<\/time>/);
  assert.match(html, /Restore Original/);
  assert.equal(app.records("music_restore").length, 0);
});

test("restore requires confirmation, keeps a rejected row and refreshes an active file after success", async () => {
  let answer = "Cancel";
  let restored = false;
  let changed = true;
  const app = setup({
    music_tagged: () => restored ? [] : [taggedEntry],
    music_inspect: () => restored ? snapshot : { ...snapshot, fields: candidate.fields, digest: "tagged" },
    "plugin:dialog|message": () => answer,
    music_restore: () => {
      if (changed) throw Error("File changed since tagging.");
      restored = true;
    },
  });
  await app.music.show();
  await app.fire("search", "submit");
  assert.equal(app.control("result").hidden, false);
  await app.restore(taggedEntry.id);
  assert.equal(app.records("music_restore").length, 0);
  const dialog = app.records("plugin:dialog|message")[0];
  assert.ok(dialog.message.includes(taggedEntry.path));
  assert.ok(dialog.message.includes(taggedEntry.backup));
  answer = "Restore Original";
  await app.restore(taggedEntry.id);
  assert.equal(app.control("tagged-count").textContent, "(1)");
  assert.match(app.control("tagged-status").textContent, /File changed/);
  assert.equal(app.control("result").hidden, false);
  changed = false;
  await app.restore(taggedEntry.id);
  assert.equal(app.records("music_restore").at(-1).id, taggedEntry.id);
  assert.equal(app.control("tagged-list").innerHTML, "");
  assert.equal(app.control("tagged-count").textContent, "(0)");
  assert.match(app.control("tagged-status").textContent, /Original restored/);
  assert.equal(app.control("result").hidden, true);
  assert.equal(app.control("artist").value, fields.artist);
  await app.fire("search", "submit");
  assert.equal(app.records("music_lookup").at(-1).digest, snapshot.digest);
});

test("retry messages stay visible and a late startup result cannot hide a new automatic tag", async () => {
  let finish;
  const startup = new Promise(resolve => { finish = resolve; });
  let first = true;
  const app = setup({ music_tagged: () => {
    if (!first) return [taggedEntry];
    first = false;
    return startup;
  } });
  const opening = app.music.show();
  app.music.downloadResult({ path, state: "working", message: "Retrying MusicBrainz…" });
  assert.match(app.control("progress").textContent, /Retrying MusicBrainz/);
  app.music.downloadResult({ path, state: "tagged", message: "Tagged" });
  finish([]);
  await opening;
  assert.equal(app.control("tagged-count").textContent, "(1)");
  assert.match(app.control("tagged-list").innerHTML, /Song/);
  assert.equal(app.control("count").hidden, true);
});

test("dismissing the last review immediately re-enables restore and file selection", async () => {
  const app = setup({
    music_tagged: () => [taggedEntry],
    music_pending: () => [{ path: "/library/hold.mp3", state: "review", message: "Uncertain" }],
  });
  const button = { dataset: { restore: taggedEntry.id } };
  app.control("tagged-list").querySelectorAll = () => [button];
  app.music.loadPreferences({ auto_music_tag: true });
  await app.music.show();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(button.disabled, false);
  await app.fire("dismiss");
  assert.equal(app.records("music_dismiss").length, 1);
  assert.equal(button.disabled, false);
  assert.equal(app.control("add").disabled, false);
});
