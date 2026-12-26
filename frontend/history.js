const historyView = (() => {
  const pageSize = 50;
  const outcomes = {
    success: { label: "Successful", style: "ok" },
    failed: { label: "Failed", style: "err" },
    cancelled: { label: "Cancelled", style: "warn" },
    skipped: { label: "Skipped", style: "muted" },
  };
  const dateFormat = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });
  const element = (id) => document.getElementById(id);
  let records = [];
  let visible = [];
  let visibleCount = pageSize;
  let revision = 0;
  let loading = false;
  let loadFailed = false;
  let clearing = false;
  let downloading = false;

  function setStatus(message, style = "") {
    const status = element("history-status");
    status.className = style ? `compact-hint var-${style}` : "compact-hint";
    status.textContent = message;
  }

  function updateControls() {
    element("history-clear").disabled = loading || clearing || downloading || (!records.length && !loadFailed);
    element("history-refresh").disabled = loading || clearing;
  }

  function urlField(label, value, field, index) {
    if (!value) return "";
    return `<dt>${label} URL</dt><dd><span>${escapeHtml(value)}</span>
      <button type="button" data-copy="${field}" data-index="${index}">Copy ${label.toLowerCase()} URL</button></dd>`;
  }

  function formatRecord(record, index) {
    const outcome = outcomes[record.status];
    const date = new Date(record.timestamp_ms);
    const filename = record.output_path?.split(/[\\/]/).pop();
    const item = Number.isSafeInteger(record.playlist_index) && record.playlist_index > 0
      ? `Playlist item ${record.playlist_index}` : "";
    const title = record.title || filename || item || record.playlist_title ||
      (record.playlist_url ? "Untitled playlist" : "Untitled download");
    const playlist = record.playlist_title && record.playlist_title !== title ? record.playlist_title : "";
    const source = [record.channel, playlist, item === title ? "" : item].filter(Boolean).map(escapeHtml).join(" · ");
    return `<details class="history-item">
      <summary>
        <span class="history-description">
          <bdi>${escapeHtml(title)}</bdi>
          ${source ? `<span class="history-source">${source}</span>` : ""}
          ${filename && filename !== title ? `<span class="history-file">${escapeHtml(filename)}</span>` : ""}
        </span>
        <span class="history-result">
          <span class="var-${outcome.style}">${outcome.label}</span>
          <time datetime="${date.toISOString()}">${dateFormat.format(date)}</time>
        </span>
      </summary>
      <dl>
        ${record.status === "failed" ? `<dt>Error</dt><dd>${escapeHtml(record.error || "No error details recorded")}</dd>` : ""}
        ${urlField("Video", record.video_url, "video_url", index)}
        ${urlField("Playlist", record.playlist_url, "playlist_url", index)}
        <dt>Location</dt><dd>${escapeHtml(record.output_path || "No output path recorded")}</dd>
      </dl>
    </details>`;
  }

  function render() {
    const search = element("history-search").value.trim().toLowerCase();
    const filter = element("history-filter").value;
    const matches = records.filter((record) => {
      if (filter && filter !== record.status) return false;
      return !search || [record.title, record.channel, record.playlist_title, record.video_url,
        record.playlist_url, record.output_path, record.error].some((value) => value?.toLowerCase().includes(search));
    });
    const list = element("history-list");
    visible = matches.slice(0, visibleCount);
    list.innerHTML = visible.map(formatRecord).join("");
    list.hidden = !visible.length;
    element("history-more").hidden = visible.length === matches.length;
    if (loadFailed) setStatus("Could not load history. Try Refresh.", "err");
    else if (!records.length) setStatus("Download history is empty.");
    else if (!matches.length) setStatus("No downloads match your search or filter.");
    else setStatus(`Showing ${visible.length} of ${matches.length} ${matches.length === 1 ? "record" : "records"}`);
  }

  async function refresh() {
    if (clearing) return;
    const request = ++revision;
    loading = true;
    updateControls();
    setStatus("Loading history…");
    try {
      const entries = await invoke("load_history");
      if (request !== revision) return;
      records = entries;
      loadFailed = false;
      render();
    } catch {
      if (request !== revision) return;
      records = [];
      loadFailed = true;
      render();
    } finally {
      if (request === revision) {
        loading = false;
        updateControls();
      }
    }
  }

  async function copyUrl(event) {
    const button = event.target.closest("button[data-copy]");
    if (!button) return;
    const { index, copy } = button.dataset;
    const record = visible[index];
    if (!record || !record[copy]) return;
    try {
      await invoke("plugin:clipboard-manager|write_text", { text: record[copy] });
      setStatus("URL copied to the clipboard.", "ok");
    } catch {
      setStatus("Could not copy the URL. Select the text and copy it manually.", "err");
    }
  }

  async function clearHistory() {
    if (element("history-clear").disabled) return;
    clearing = true;
    updateControls();
    try {
      const answer = await invoke("plugin:dialog|message", {
        title: "Clear Download History",
        kind: "warning",
        message: "Remove all download records from this device? Your downloaded files will remain in place.",
        buttons: { OkCancelCustom: ["Clear History", "Cancel"] },
      });
      if (answer !== "Clear History" || downloading) return;
      await invoke("clear_history");
      records = [];
      loadFailed = false;
      render();
      element("history-warning").hidden = true;
    } catch {
      setStatus("Could not clear history. Try again after downloads finish.", "err");
    } finally {
      clearing = false;
      updateControls();
    }
  }

  function setup() {
    function filterRecords() {
      visibleCount = pageSize;
      element("history-list").scrollTop = 0;
      render();
    }
    element("history-search").addEventListener("input", filterRecords);
    element("history-filter").addEventListener("change", filterRecords);
    element("history-refresh").addEventListener("click", refresh);
    element("history-clear").addEventListener("click", clearHistory);
    element("history-list").addEventListener("click", copyUrl);
    element("history-more").addEventListener("click", () => {
      visibleCount += pageSize;
      render();
    });
  }

  function setDownloading(active) {
    downloading = active;
    updateControls();
    if (!active && !element("history-panel").hidden) refresh();
  }

  function reportSaveError() {
    const warning = element("history-warning");
    warning.textContent = "A download history record could not be saved. Check access to the app’s settings folder.";
    warning.hidden = false;
  }

  return { setup, refresh, setDownloading, reportSaveError };
})();
