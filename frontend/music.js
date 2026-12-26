window.musicView = (() => {
  const element = (name) => document.getElementById("music-" + name);
  const tags = [
    ["title", "Title"], ["artist", "Artist"], ["album", "Album"],
    ["album_artist", "Album artist"], ["year", "Year"], ["track", "Track"], ["disc", "Disc"],
  ];
  const identifiers = [["recording_id", "Recording ID"], ["release_id", "Release ID"]];
  const files = new Map();
  const queue = [];
  let active;
  let running = false;
  let toolsReady = false;
  let recentBefore;
  let writing = false;
  const keys = [
    { name: "key", label: "application", state: "", options: {} },
    { name: "user-key", label: "user", state: "", options: { user: true } },
  ];
  let keyBusy = false;
  let restoring;
  let restoringPaths = new Set();
  const downloadResults = new Map();
  let tagged = new Map();
  let taggedRequest = 0;
  let taggedReady;

  function reviewOnly() {
    return !element("filter").hidden && !element("all").checked;
  }

  function visibleFiles() {
    const list = [...files.values()];
    return reviewOnly() ? list.filter((file) => file.review || file.tagging) : list;
  }

  function updateReviewCount() {
    const count = [...files.values()].filter((file) => file.review).length;
    element("count").hidden = !count;
    element("count").textContent = count ? String(count) : "";
    element("count").setAttribute?.("aria-label", count + " to review");
    element("summary").textContent = count ? count + " to review" : "No MP3s need review.";
    element("filter").hidden = !element("auto-tag").checked && !count && !downloadResults.size;
  }

  function updateKeyControls() {
    for (const key of keys) {
      const saved = key.state === "saved";
      const save = element(key.name + "-save");
      const forget = element(key.name + "-forget");
      const input = element(key.name);
      input.disabled = keyBusy;
      save.hidden = !saved && key.state !== "empty";
      save.disabled = keyBusy || !input.value.trim();
      save.textContent = saved ? "Replace saved key" : "Save to Keychain";
      forget.hidden = !saved;
      forget.disabled = keyBusy;
      input.placeholder = saved ? "Optional session override" : "";
    }
    updateControls();
  }

  function keyStatus(key, message, style = "") {
    const label = element(key.name + "-status");
    label.textContent = message;
    label.className = "compact-hint" + (style ? " var-" + style : "");
  }

  async function checkKey(key) {
    try {
      key.state = await invoke("acoustid_status", key.options);
      if (key.state === "saved") {
        keyStatus(key, "AcoustID " + key.label + " key saved in macOS Keychain.", "ok");
      } else if (key.state === "empty") {
        keyStatus(key, "Use a key for this session or save it to macOS Keychain.");
      } else if (key.state === "unsupported") {
        keyStatus(key, "Your key stays in this session.");
      } else {
        throw new Error("Unexpected key status");
      }
    } catch {
      key.state = "";
      keyStatus(key, "Could not check Keychain. Enter a key for this session or reopen the tab to retry.", "warn");
    }
  }

  async function checkKeys() {
    if (keyBusy) return;
    keyBusy = true;
    updateKeyControls();
    try {
      await Promise.all(keys.map(checkKey));
    } finally {
      keyBusy = false;
      updateKeyControls();
    }
  }

  async function saveKey(key) {
    const input = element(key.name);
    const apiKey = input.value.trim();
    if (!apiKey || keyBusy || element(key.name + "-save").hidden) return;
    keyBusy = true;
    updateKeyControls();
    try {
      await invoke("acoustid_save", { apiKey, ...key.options });
      input.value = "";
      key.state = "saved";
      keyStatus(key, "AcoustID " + key.label + " key saved in macOS Keychain.", "ok");
    } catch {
      keyStatus(key, "Could not save the key. Check the key and Keychain access, then try again.", "err");
    } finally {
      keyBusy = false;
      updateKeyControls();
    }
  }

  async function forgetKey(key) {
    if (keyBusy || key.state !== "saved") return;
    keyBusy = true;
    updateKeyControls();
    try {
      const answer = await invoke("plugin:dialog|message", {
        title: "Forget AcoustID " + key.label + " key",
        kind: "warning",
        message: "Remove the saved AcoustID " + key.label + " key from macOS Keychain and clear its field?",
        buttons: { OkCancelCustom: ["Forget key", "Cancel"] },
      });
      if (answer !== "Forget key") return;
      await invoke("acoustid_forget", key.options);
      element(key.name).value = "";
      key.state = "empty";
      keyStatus(key, "AcoustID " + key.label + " key removed from macOS Keychain.");
    } catch {
      keyStatus(key, "Could not remove the key. Check Keychain access and try again.", "err");
    } finally {
      keyBusy = false;
      updateKeyControls();
    }
  }

  function notice(message, style = "") {
    element("notice").className = "compact-hint" + (style ? " var-" + style : "");
    element("notice").textContent = message;
  }

  function taggedStatus(message, style = "") {
    const label = element("tagged-status");
    label.className = "compact-hint" + (style ? " var-" + style : "");
    label.textContent = message;
  }

  function renderTagged() {
    const list = element("tagged-list");
    const focused = document.activeElement?.dataset?.restore;
    element("tagged-count").textContent = "(" + tagged.size + ")";
    list.innerHTML = [...tagged.values()].map(({ id, path, fields, reason, timestamp_ms }) => {
      const date = new Date(timestamp_ms);
      const title = escapeHtml(fields.title);
      const album = [fields.album, fields.year, fields.track && "Track " + fields.track].filter(Boolean).join(" · ");
      return `<div class="music-tagged-entry" role="listitem">
        <div>
          <strong><bdi>${title}</bdi></strong> · <bdi>${escapeHtml(fields.artist)}</bdi>
          <p>${escapeHtml(album)}</p>
          <p class="compact-hint">${escapeHtml(reason)}</p>
          <time>${escapeHtml(date.toLocaleString())}</time>
          <p class="music-path"><bdi>${escapeHtml(path)}</bdi></p>
        </div>
        <button type="button" data-restore="${escapeHtml(id)}" aria-label="Restore Original for ${title}">Restore Original</button>
      </div>`;
    }).join("");
    updateRestoreButtons();
    if (focused) {
      const button = [...list.querySelectorAll("button[data-restore]")].find(b => b.dataset.restore === focused);
      (button || element("tagged").querySelector("summary")).focus({ preventScroll: true });
    }
  }

  function updateRestoreButtons() {
    if (!tagged.size) return;
    for (const button of element("tagged-list").querySelectorAll("button[data-restore]")) {
      const entry = tagged.get(button.dataset.restore);
      const file = files.get(entry?.path);
      button.disabled = writing || !entry || !!(file?.tagging || file?.busy || file?.queued);
    }
  }

  async function loadTagged() {
    const request = ++taggedRequest;
    try {
      const entries = await invoke("music_tagged");
      if (request !== taggedRequest) return;
      entries.sort((a, b) => b.timestamp_ms - a.timestamp_ms);
      tagged = new Map(entries.map(row => [row.id, row]));
      renderTagged();
      if (element("tagged-status").className === "compact-hint") {
        taggedStatus(tagged.size ? "" : "No automatically tagged MP3s yet.");
      }
    } catch {
      if (request !== taggedRequest) return;
      element("tagged-count").textContent = "Unavailable";
      taggedStatus("Could not load automatic tags. Reopen this section to retry.");
    }
  }

  async function restoreOriginal(id) {
    const entry = tagged.get(id);
    const file = files.get(entry?.path);
    if (!entry || writing || file?.tagging || file?.busy || file?.queued) return;
    writing = true;
    updateControls();
    try {
      const action = "Restore Original";
      const answer = await invoke("plugin:dialog|message", {
        title: action,
        kind: "warning",
        message: [
          entry.fields.title + " · " + entry.fields.artist,
          entry.path, "", "Replace this MP3 with its verified pre-tagging backup?",
          entry.backup,
        ].join("\n"),
        buttons: { OkCancelCustom: [action, "Cancel"] },
      });
      if (answer !== action) return;
      if (files.get(entry.path) !== file || !tagged.has(id)) {
        taggedStatus("This entry changed. Check the current file before restoring.", "warn");
        return;
      }
      await invoke("music_restore", { id });
      ++taggedRequest;
      tagged.delete(id);
      renderTagged();
      taggedStatus("Original restored for " + entry.fields.title + ".", "ok");
      if (file && files.get(entry.path) === file) {
        clearPreview(file);
        file.snapshot = null;
        file.query = null;
        file.saved = false;
        status(file, "Original restored.", "ok");
        if (active === file) {
          renderTrack(file);
          await enqueue(file, false);
        }
      }
      await loadTagged();
    } catch (error) {
      taggedStatus(String(error), "err");
    } finally {
      writing = false;
      showSelection();
      updateControls();
    }
  }

  function status(file, message, style = "") {
    file.message = message;
    file.style = style;
    if (active === file) {
      element("status").className = "compact-hint" + (style ? " var-" + style : "");
      element("status").textContent = message;
    }
  }

  function renderFiles() {
    updateReviewCount();
    const list = visibleFiles();
    element("workspace").hidden = !list.length;
    const focusedIndex = document.activeElement?.dataset?.file;
    element("list").innerHTML = list.map((file, index) => {
      const label = file.path.split(/[\\/]/).pop();
      const state = file.tagging ? "Tagging…" : file.busy ? "Working…" : file.review ? "Needs review"
        : file.saved ? "Saved" : file.style === "err" ? "Check file"
        : file.candidates.length ? "Review match" : file.queued ? "Waiting" : "Ready";
      return `<button type="button" data-file="${index}" aria-pressed="${file === active}" title="${escapeHtml(file.path)}">
        <bdi>${escapeHtml(label)}</bdi><small>${state}</small></button>`;
    }).join("");
    if (focusedIndex !== undefined) {
      element("list").querySelector(`button[data-file="${Number(focusedIndex)}"]`)?.focus({ preventScroll: true });
    }
  }

  function comparison(file) {
    const candidate = file?.candidates[file.choice];
    if (!candidate) return [];
    const rows = tags.map(([key, label]) => {
      const current = file.snapshot.fields[key];
      const proposed = candidate.fields[key];
      const equivalent = key === "year" && current.split("-")[0] === proposed ||
        (key === "track" || key === "disc") && /^\d+$/.test(proposed) && current.split("/")[0].replace(/^0+/, "") === proposed.replace(/^0+/, "");
      return { label, current, proposed: equivalent ? current : proposed };
    });
    for (const [key, label] of identifiers) {
      const current = file.snapshot[key] || "";
      const proposed = candidate[key];
      if (proposed) rows.push({
        label, current, proposed: current.toLowerCase() === proposed.toLowerCase() ? current : proposed,
        identifier: true,
      });
    }
    return rows;
  }

  function changesFor(file, overwrite) {
    const rows = comparison(file);
    const changes = rows.filter(({ current, proposed }) => proposed && proposed !== current);
    if (overwrite) return changes;
    if (changes.some(({ current, identifier }) => current && identifier)) return [];
    const conflict = changes.some(({ current }) => current);
    const fields = file?.candidates[file.choice]?.fields;
    const complete = fields?.title && fields.artist && fields.album;
    return changes.filter(({ current, identifier }) => !current && (!identifier || (complete && !conflict)));
  }

  function canAddArt(file, overwrite) {
    if (!file?.art || file.snapshot.has_art || !file.includeArt) return false;
    const album = file.candidates[file.choice]?.fields.album;
    const existing = file.snapshot.fields.album;
    return !!album && (overwrite || !existing || album === existing);
  }

  function updateControls() {
    updateRestoreButtons();
    const busy = writing || !active?.snapshot || active.busy || active.queued || active.tagging;
    element("dismiss").disabled = writing || !!active?.busy || !!active?.queued || !!active?.tagging;
    for (const name of ["title", "artist", "album", "submit", "match", "art"]) element(name).disabled = !!busy;
    element("add").disabled = writing;
    element("refresh").disabled = element("dismiss").disabled;
    element("fingerprint").disabled = !!busy || !toolsReady || keyBusy;
    const changes = changesFor(active, true);
    const conflictingId = changes.some(({ current, identifier }) => current && identifier);
    const artwork = canAddArt(active, false);
    element("fill").disabled = !!busy || conflictingId || !(artwork || changesFor(active, false).length);
    element("replace").disabled = !!busy || !changes.some(({ current }) => current);
  }

  function renderPreview() {
    if (!active) return;
    const candidate = active.candidates[active.choice];
    element("result").hidden = !active.candidates.length;
    element("match").innerHTML = '<option value="">Select a release</option>' + active.candidates.map((item, index) => {
      const { album, year, artist, title, track } = item.fields;
      const label = [album, year, artist, title, track && "Track " + track, item.release_id].filter(Boolean).join(" · ");
      return `<option value="${index}">${escapeHtml(label)}</option>`;
    }).join("");
    element("match").value = active.choice;
    const rows = comparison(active);
    const conflict = rows.some(({ current, proposed, identifier }) => current && identifier && current !== proposed);
    element("reason").textContent = conflict
      ? "This file has a different MusicBrainz ID. Check the recording and release before correcting it."
      : candidate?.reason || "";
    element("values").innerHTML = rows.map(({ current, proposed, label }) => {
      const highlight = proposed && proposed !== current ? ' class="music-changed"' : "";
      return `<tr><th scope="row">${label}</th><td>${escapeHtml(current || "—")}</td>
        <td${highlight}>${escapeHtml(proposed || "—")}</td></tr>`;
    }).join("");
    const art = element("artwork");
    art.innerHTML = "";
    if (active.art) {
      const image = document.createElement("img");
      image.src = active.art;
      image.alt = "Proposed album cover";
      art.appendChild(image);
    }
    const differentAlbum = active.art && !active.snapshot.has_art && active.snapshot.fields.album &&
      active.snapshot.fields.album !== candidate?.fields.album;
    element("art-note").textContent = differentAlbum
      ? "This cover can be added when you correct the album tag." : active.artMessage || "";
    element("include-art").hidden = !(active.art && !active.snapshot.has_art);
    element("art").checked = active.includeArt;
    updateControls();
  }

  function renderTrack(file) {
    if (active !== file) return;
    element("file").textContent = file.path;
    element("dismiss").hidden = !file.review;
    element("review-reason").hidden = !file.review;
    element("review-reason").textContent = file.review || "";
    for (const name of ["artist", "title", "album"]) element(name).value = file.query?.[name] || "";
    status(file, file.message, file.style);
    renderPreview();
  }

  function clearPreview(file) {
    file.candidates = [];
    file.choice = "";
    file.art = null;
    file.artMessage = "";
    file.includeArt = true;
    file.artRevision++;
  }

  async function inspect(file) {
    file.snapshot = await invoke("music_inspect", { path: file.path });
    const { fields } = file.snapshot;
    file.query = {
      ...fields,
      title: fields.title || file.title || file.path.split(/[\\/]/).pop()
        .replace(/\.mp3$/i, "").replace(/^\d{1,4}\s+-\s+/, ""),
      artist: fields.artist || file.channel || "",
      album: fields.album,
    };
    if (!file.saved) status(file, "Check the search fields and choose how to identify this recording.");
  }

  async function previewArt(file) {
    const candidate = file.candidates[file.choice];
    const revision = ++file.artRevision;
    file.art = null;
    file.includeArt = true;
    file.artMessage = candidate ? "Checking cover art…" : "";
    renderPreview();
    if (!candidate) return;
    try {
      const url = await invoke("music_art", { releaseId: candidate.release_id });
      if (file.artRevision !== revision) return;
      file.art = /^data:image\/(?:png|jpeg|webp);base64,[a-z0-9+/=]+$/i.test(url) ? url : null;
      file.artMessage = file.snapshot.has_art ? "This file already has cover art. It will be kept."
        : file.art ? "" : "No cover art found for this release.";
    } catch {
      if (file.artRevision !== revision) return;
      file.artMessage = "Cover art is unavailable. You can still save text tags.";
    }
    if (active === file) renderPreview();
  }

  async function lookup(file, credentials) {
    clearPreview(file);
    status(file, credentials.apiKey || credentials.useSavedKey ? "Identifying the recording by sound…" : "Searching MusicBrainz…");
    if (active === file) renderPreview();
    const { candidates, warnings } = await invoke("music_lookup", {
      path: file.path, digest: file.snapshot.digest, query: file.query, ...credentials,
    });
    file.candidates = candidates;
    const confident = candidates.filter((item) => item.confident);
    if (confident.length === 1) file.choice = String(candidates.indexOf(confident[0]));
    const message = !candidates.length ? "No match found. Edit the search or identify by sound."
      : file.choice ? "Confident match. Review the proposed tags."
      : "Check the recording and choose the correct release.";
    status(file, [message, ...warnings].join(" "), file.choice ? "ok" : "warn");
    if (active === file && file.choice) await previewArt(file);
  }

  async function processQueue() {
    if (running) return;
    running = true;
    while (queue.length) {
      const { file, search, credentials } = queue.shift();
      if (files.get(file.path) !== file) continue;
      file.queued = false;
      if (search && !file.manual && (!element("auto").checked || element("auto-tag").checked)) {
        renderFiles();
        updateControls();
        continue;
      }
      file.busy = true;
      renderFiles();
      updateControls();
      try {
        if (!file.snapshot) await inspect(file);
        if (files.get(file.path) === file && search &&
            (file.manual || (element("auto").checked && !element("auto-tag").checked))) {
          await lookup(file, credentials);
        }
      } catch (error) {
        status(file, String(error), "err");
      } finally {
        file.busy = false;
        renderFiles();
        renderTrack(file);
      }
    }
    running = false;
  }

  function enqueue(file, search, credentials = {
    apiKey: "", useSavedKey: false, userKey: "", useSavedUserKey: false,
  }) {
    if (file.busy || file.queued) return;
    file.queued = true;
    queue.push({ file, search, credentials });
    renderFiles();
    updateControls();
    return processQueue();
  }

  function select(file) {
    if (!file || writing) return;
    active = file;
    renderFiles();
    renderTrack(file);
    if (!file.snapshot && !file.tagging) enqueue(file, false);
    else if (file.choice && !file.art && !file.artMessage) void previewArt(file);
  }

  function refresh(file) {
    if (!file || file.queued || file.busy || file.tagging || writing) return;
    clearPreview(file);
    file.snapshot = null;
    file.query = null;
    file.saved = false;
    status(file, "Reading MP3 tags…");
    renderTrack(file);
    return enqueue(file, false);
  }

  function showSelection() {
    renderFiles();
    const list = visibleFiles();
    if (list.includes(active) || writing) return;
    active = undefined;
    if (list.length) select(list[0]);
    else updateControls();
  }

  function add(entries, automatic = false) {
    const added = [];
    for (const entry of entries) {
      if (!entry.path) continue;
      let file = files.get(entry.path);
      if (file && entry.timestamp_ms && !file.timestamp_ms && (file.review || file.saved || file.tagging)) {
        file.timestamp_ms = entry.timestamp_ms;
      }
      if (!file || (entry.timestamp_ms && entry.timestamp_ms !== file.timestamp_ms && !file.tagging)) {
        const selected = active === file && !!file;
        file = { ...entry, message: "", style: "", artRevision: 0 };
        clearPreview(file);
        files.set(entry.path, file);
        if (selected) {
          active = file;
          renderTrack(file);
        }
      }
      added.push(file);
      if (automatic && !file.saved && !file.review && !file.tagging && !file.candidates.length) enqueue(file, true);
      else if (active === file && !file.snapshot && !file.tagging) enqueue(file, false);
    }
    showSelection();
    return added;
  }

  async function pick() {
    try {
      const paths = await invoke("music_pick");
      if (!paths?.length) return;
      element("all").checked = true;
      const selected = add(paths.map((path) => ({ path })));
      for (const file of selected) {
        if (file.snapshot) refresh(file);
      }
      select(selected[0]);
      notice("");
    } catch (error) {
      notice(String(error), "err");
    }
  }

  async function show() {
    const tools = invoke("music_tools").catch(() => false);
    const keyCheck = checkKeys();
    try {
      await restoring;
      await taggedReady;
      add(await invoke("music_recent"));
      if (!reviewOnly()) notice(files.size ? "" : "Choose an MP3 or download one to begin.");
    } catch (error) {
      notice(String(error), "err");
    }
    toolsReady = await tools;
    element("tools").textContent = toolsReady ? "fpcalc is ready." : "Install fpcalc to identify recordings by sound.";
    updateControls();
    await keyCheck;
  }

  function search(fingerprint) {
    if (fingerprint && keyBusy) return;
    if (!active?.snapshot || writing || active.busy || active.queued) return;
    let credentials;
    if (fingerprint) {
      const missing = keys.find((key) => !element(key.name).value.trim() && key.state !== "saved");
      if (missing) {
        element("acoustid").open = true;
        element(missing.name).focus();
        status(active, "Enter your AcoustID " + missing.label + " key to identify the recording by sound.", "warn");
        return;
      }
      const apiKey = element("key").value.trim();
      const userKey = element("user-key").value.trim();
      credentials = { apiKey, userKey, useSavedKey: !apiKey, useSavedUserKey: !userKey };
    }
    if (!fingerprint && !active.query.title) {
      status(active, "Enter a track title to search.", "warn");
      return;
    }
    active.manual = true;
    return enqueue(active, true, credentials);
  }

  function edit(event) {
    if (!active?.snapshot || writing || active.busy || active.queued) return;
    const field = event.target.id.replace("music-", "");
    active.query[field] = event.target.value.trim();
    clearPreview(active);
    status(active, "Search again to compare your updated details.");
    renderPreview();
  }

  async function apply(overwrite) {
    if (writing || !active || element(overwrite ? "replace" : "fill").disabled) return;
    const file = active;
    const candidate = file.candidates[file.choice];
    if (!candidate) return;
    const artwork = canAddArt(file, overwrite);
    const changes = changesFor(file, overwrite);
    if (!changes.length && !artwork) return;
    writing = true;
    updateControls();
    try {
      const action = overwrite ? "Correct tags" : "Fill missing tags";
      const details = changes.map(({ label, current, proposed }) =>
        `${label}  ${current || "—"} → ${proposed}`);
      if (artwork) details.push("Add cover art");
      const answer = await invoke("plugin:dialog|message", {
        title: action,
        kind: overwrite ? "warning" : "info",
        message: [file.path, "", ...details, "", "A backup will be saved before the file changes."].join("\n"),
        buttons: { OkCancelCustom: [action, "Cancel"] },
      });
      if (answer !== action) return;
      if (files.get(file.path) !== file) {
        notice("This file changed during review. Check the new tags before saving.", "warn");
        return;
      }
      const backup = await invoke("music_apply", {
        path: file.path, digest: file.snapshot.digest, candidate, overwrite, artwork,
      });
      if (file.review && reviewOnly()) notice("Tags saved. Backup saved at " + backup, "ok");
      file.saved = true;
      if ([...tagged.values()].some(row => row.path === file.path)) void loadTagged();
      file.review = "";
      clearPreview(file);
      file.snapshot = null;
      try {
        await inspect(file);
        status(file, "Tags saved. Backup saved at " + backup, "ok");
      } catch {
        status(file, "Tags saved. Select this file again to refresh the preview. Backup saved at " + backup, "warn");
      }
    } catch (error) {
      status(file, String(error), "err");
    } finally {
      writing = false;
      showSelection();
      renderTrack(file);
    }
  }

  async function dismiss() {
    const file = active;
    if (!file?.review || element("dismiss").disabled) return;
    writing = true;
    updateControls();
    try {
      await invoke("music_dismiss", { path: file.path });
      if (reviewOnly()) notice("Review dismissed. The MP3 is unchanged.");
      file.review = "";
      status(file, "Review dismissed. The MP3 is unchanged.");
    } catch (error) {
      status(file, String(error), "err");
    } finally {
      writing = false;
      showSelection();
      renderTrack(file);
    }
  }

  function setResult(result) {
    const previous = files.get(result.path);
    const file = { ...result, artRevision: 0 };
    clearPreview(file);
    file.tagging = result.state === "working";
    file.saved = result.state === "tagged";
    file.review = file.saved || file.tagging ? "" : result.message || "Check this MP3.";
    file.style = file.saved ? "ok" : result.state === "error" ? "err" : "";
    files.set(file.path, file);
    if (active === previous && previous) {
      active = file;
      renderTrack(file);
      if (!file.tagging && !element("panel").hidden) enqueue(file, false);
    }
  }

  async function restoreReviews() {
    try {
      const pending = await invoke("music_pending");
      for (const result of pending) {
        if (!restoringPaths.has(result.path)) setResult(result);
      }
      renderFiles();
    } catch {
      notice("Could not load saved MP3 reviews. Reopen the app to try again.", "err");
    } finally {
      restoringPaths = null;
    }
  }

  function downloadResult(result) {
    if (!result?.path) return;
    restoringPaths?.add(result.path);
    downloadResults.set(result.path, result.state);
    setResult(result);
    if (result.state === "tagged") void loadTagged();
    updateRestoreButtons();
    if (element("panel").hidden) renderFiles();
    else showSelection();
    const states = [...downloadResults.values()];
    const saved = states.filter((state) => state === "tagged").length;
    const review = states.filter((state) => state === "review" || state === "error").length;
    const progress = element("progress");
    const label = result.path.split(/[\\/]/).pop();
    progress.textContent = result.state === "working" ? "Checking " + label + "… " + (result.message || "")
      : `MP3 tagging · ${saved} tagged · ${review} flagged for review`;
    progress.className = "compact-hint" + (review ? " var-warn" : "");
  }

  async function beforeDownload() {
    recentBefore = null;
    downloadResults.clear();
    element("progress").textContent = "";
    if (element("auto-tag").checked) {
      return {
        autoMusicTag: true,
        musicSessionKey: element("key").value.trim(),
        musicSessionUserKey: element("user-key").value.trim(),
      };
    }
    if (!element("auto").checked) return;
    try {
      const entries = await invoke("music_recent");
      recentBefore = new Set(entries.map((item) => item.timestamp_ms + "|" + item.path));
    } catch {
      notice("Automatic lookup could not check previous downloads. Choose MP3s to review them manually.", "warn");
    }
  }

  async function afterDownload() {
    const before = recentBefore;
    recentBefore = null;
    if (!before && element("panel").hidden) return;
    try {
      const entries = await invoke("music_recent");
      const fresh = before && element("auto").checked && !element("auto-tag").checked
        ? entries.filter((item) => !before.has(item.timestamp_ms + "|" + item.path)) : [];
      add(fresh, true);
      if (!element("panel").hidden) add(entries);
    } catch (error) {
      notice(String(error), "err");
    }
  }

  function updateTagMode() {
    const enabled = element("auto-tag").checked;
    element("auto").disabled = enabled;
    element("auto-note").hidden = !enabled;
    element("all").checked = false;
    if (element("panel").hidden) renderFiles();
    else showSelection();
  }

  function setup() {
    restoring = restoreReviews();
    taggedReady = loadTagged();
    element("tagged").addEventListener("toggle", () => {
      if (element("tagged").open) void loadTagged();
    });
    element("tagged-list").addEventListener("click", event => {
      const button = event.target.closest("button[data-restore]");
      if (button && !button.disabled) return restoreOriginal(button.dataset.restore);
    });
    for (const key of keys) {
      element(key.name).addEventListener("input", updateKeyControls);
      element(key.name + "-save").addEventListener("click", () => saveKey(key));
      element(key.name + "-forget").addEventListener("click", () => forgetKey(key));
    }
    element("auto").addEventListener("change", (event) => saveConfig({ auto_music_lookup: event.target.checked }));
    element("auto-tag").addEventListener("change", (event) => {
      updateTagMode();
      saveConfig({ auto_music_tag: event.target.checked });
    });
    element("all").addEventListener("change", showSelection);
    element("dismiss").addEventListener("click", dismiss);
    element("add").addEventListener("click", pick);
    element("refresh").addEventListener("click", () => refresh(active));
    element("list").addEventListener("click", (event) => {
      const button = event.target.closest("button[data-file]");
      if (button) select(visibleFiles()[Number(button.dataset.file)]);
    });
    element("search").addEventListener("submit", (event) => {
      event.preventDefault();
      return search(false);
    });
    element("fingerprint").addEventListener("click", () => search(true));
    for (const name of ["title", "artist", "album"]) element(name).addEventListener("input", edit);
    element("match").addEventListener("change", () => {
      if (!active || writing) return;
      active.choice = element("match").value;
      return previewArt(active);
    });
    element("art").addEventListener("change", () => {
      active.includeArt = element("art").checked;
      updateControls();
    });
    element("fill").addEventListener("click", () => apply(false));
    element("replace").addEventListener("click", () => apply(true));
  }

  function loadPreferences(config) {
    element("auto").checked = config.auto_music_lookup === true;
    element("auto-tag").checked = config.auto_music_tag === true;
    updateTagMode();
  }

  return { setup, show, loadPreferences, beforeDownload, afterDownload, downloadResult };
})();
