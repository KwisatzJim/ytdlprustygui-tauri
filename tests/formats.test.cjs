const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');

function setup(downloadResult, cancelResult, dependencies = [], config = {}) {
  const elements = new Map();
  const calls = [];
  let resolveFetch, rejectFetch, start;
  const pending = new Promise((resolve, reject) => {
    resolveFetch = resolve;
    rejectFetch = reject;
  });
  const element = (id) => {
    if (!elements.has(id)) elements.set(id, {
      id, value: '', innerHTML: '', style: {}, parentElement: { style: {} }, dataset: {},
      listeners: {}, addEventListener(event, listener) { this.listeners[event] = listener; },
      classList: { toggle() {} }, setAttribute() {}, focus() { this.focused = true; },
      appendChild(option) { this.value ||= option.value; },
    });
    return elements.get(id);
  };
  element('url').value = 'https://example.com/a';
  element('output-dir').value = '/tmp/downloads';
  element('history-panel').hidden = true;
  const context = vm.createContext({
    window: { __TAURI__: { core: { Channel: class {}, invoke: async (command, args) => {
      calls.push({ command, args });
      if (command === 'load_config') return config.load?.();
      if (command === 'save_config') return config.save?.(args.config);
      if (command === 'fetch_formats') return pending;
      if (command === 'download') return typeof downloadResult === 'function' ? downloadResult(args) : downloadResult;
      if (command === 'cancel_download') return cancelResult;
      if (command === 'check_dependencies') return dependencies;
      if (command === 'update_ytdlp') return { previousVersion: '2026.08.19', currentVersion: '2026.09.01', message: 'updated' };
      if (command === 'open_output_folder') return undefined;
      if (command === 'plugin:clipboard-manager|read_text') return 'https://example.com/b';
      if (command === 'load_history') return config.history?.() ?? [];
      if (command === 'music_pending' || command === 'music_tagged') return [];
      if (command === 'plugin:dialog|message') return config.confirm?.();
      if (command === 'clear_history') return config.clear?.();
      if (command === 'plugin:clipboard-manager|write_text') return config.copy?.(args.text);
    } } }, addEventListener(event, listener) { if (event === 'DOMContentLoaded') start = listener; } },
    document: {
      documentElement: { dataset: {} },
      getElementById: element,
      querySelector: () => ({ value: 'video_audio' }),
      querySelectorAll: selector => selector === '.tab-panel'
        ? [element('download-panel'), element('history-panel'), element('options-panel')]
        : selector === '[data-tab]'
          ? ['download', 'history', 'options'].map(name =>
            Object.assign(element(name + '-tab'), { dataset: { tab: name + '-panel' } }))
          : [],
      createElement: () => ({}),
    },
    getComputedStyle: () => ({ getPropertyValue: () => '' }),
  });
  vm.runInContext(fs.readFileSync('frontend/main.js', 'utf8'), context);
  vm.runInContext(fs.readFileSync('frontend/history.js', 'utf8'), context);
  return { element, calls, resolveFetch, rejectFetch, start: () => start(), run: code => vm.runInContext(code, context) };
}
const formats = { video: [{ id: '137', resolution: '1920x1080' }], audio: [{ id: '140' }] };

test('audio-only mode explains that playlist URLs download every item', () => {
  const app = setup();
  assert.equal(app.element('playlist-note').hidden, undefined);
  app.run(`document.querySelector = () => ({ value: 'audio_only' }); updateDownloadTypeUI()`);
  assert.equal(app.element('playlist-note').hidden, false);
  app.run(`document.querySelector = () => ({ value: 'video_audio' }); updateDownloadTypeUI()`);
  assert.equal(app.element('playlist-note').hidden, true);
});

test('dependency status uses text content and reports missing tools', async () => {
  const app = setup(undefined, undefined, [
    { name: 'yt-dlp', available: true, detail: '2026.09.04' },
    { name: 'FFmpeg', available: false, detail: '<missing>' },
    { name: 'FFprobe', available: true, detail: 'ffprobe version 8' }
  ]);
  await app.run('checkDependencies()');
  assert.equal(app.element('dependency-ytdlp').textContent, 'yt-dlp: Ready');
  assert.equal(app.element('dependency-ffmpeg').textContent, 'FFmpeg: Missing');
  assert.equal(app.element('dependency-ffmpeg').title, '<missing>');
  assert.match(app.element('status').textContent, /FFmpeg/);
});


test('manual yt-dlp update reports the version change and records the check time', async () => {
  const app = setup(undefined, undefined, [
    { name: 'yt-dlp', available: true, detail: '2026.09.01' },
    { name: 'FFmpeg', available: true, detail: 'ffmpeg' },
    { name: 'FFprobe', available: true, detail: 'ffprobe' }
  ]);
  await app.run('updateYtDlp(false)');
  assert.match(app.element('update-ytdlp-status').textContent, /Updated yt-dlp from 2026.08.19 to 2026.09.01/);
  assert.equal(app.calls.some(call => call.command === 'update_ytdlp'), true);
  const saved = app.calls.filter(call => call.command === 'save_config').at(-1);
  assert.equal(typeof saved.args.config.last_ytdlp_update_check, 'number');
});

test('successful download offers to open the completed output folder', async () => {
  const app = setup('completed');
  app.element('output-dir').value = '/tmp/downloads';
  app.run(`state.formatsUrl = 'https://example.com/a';
    document.getElementById('video-format').value = '137';
    document.getElementById('audio-format').value = '140'`);
  await app.run('startDownload()');
  assert.equal(app.element('open-folder-btn').style.display, 'inline-block');
  await app.run('openOutputFolder()');
  const call = app.calls.find(call => call.command === 'open_output_folder');
  assert.equal(call.args.path, '/tmp/downloads');
});

test('URL editing clears loaded formats and prevents a stale download', async () => {
  const app = setup();
  const fetching = app.run('fetchFormats()');
  app.resolveFetch(formats);
  await fetching;
  assert.equal(app.element('video-format').value, '137');
  app.element('url').value = 'https://example.com/b';
  app.run('invalidateFormats()');
  assert.equal(app.element('video-format').innerHTML, '');
  assert.equal(app.element('format-lists').style.display, 'none');
  await app.run('startDownload()');
  assert.equal(app.calls.some(c => c.command === 'download'), false);
  assert.match(app.element('queue-feedback').textContent, /Fetch formats/);
});

test('late results are discarded even when URL changes away and back', async () => {
  const app = setup();
  const fetching = app.run('fetchFormats()');
  app.element('url').value = 'https://example.com/b';
  app.run('invalidateFormats()');
  app.element('url').value = 'https://example.com/a';
  app.run('invalidateFormats()');
  app.resolveFetch(formats);
  await fetching;
  assert.equal(app.run('state.formatsUrl'), null);
  assert.equal(app.element('format-lists').style.display, 'none');
  assert.equal(app.element('fetch-btn').disabled, false);
});

test('Paste invalidates formats and late failures do not show the old URL error', async () => {
  const app = setup();
  const fetching = app.run('fetchFormats()');
  await app.run('pasteUrl()');
  app.rejectFetch('old video error');
  await fetching;
  assert.equal(app.run('state.formatsUrl'), null);
  assert.match(app.element('status').textContent, /URL changed/);
});

test('resolution preference picks the best fit and handles portrait and missing sizes', () => {
  const app = setup();
  app.run(`state.videoFormats = [
    { id: 'unknown', resolution: 'unknown' },
    { id: '4k', resolution: '3840x2160' },
    { id: 'portrait', resolution: '1080x1920' },
    { id: '720', resolution: '1280x720' }
  ]`);
  for (const [preference, expected] of [[null, '4k'], [1080, 'portrait'], [1440, 'portrait'], [480, '720'], [720, '720']]) {
    app.run(`state.config.preferred_video_resolution = ${preference}; selectBestVideoFormat()`);
    assert.equal(app.element('video-format').value, expected);
  }
  app.run(`state.videoFormats = [{ id: 'unknown', resolution: 'unknown' }]; selectBestVideoFormat()`);
  assert.equal(app.element('video-format').value, 'unknown');
});

test('saving resolution preserves output folder and audio language', async () => {
  const app = setup();
  app.run(`state.config = { output_dir: '/tmp/videos', preferred_audio_language: 'en' }`);
  await app.run('saveConfig({ preferred_video_resolution: 1080 })');
  const saved = app.calls.find(c => c.command === 'save_config').args.config;
  assert.equal(saved.output_dir, '/tmp/videos');
  assert.equal(saved.preferred_audio_language, 'en');
  assert.equal(saved.preferred_video_resolution, 1080);
});

test('audio quality follows ranking within the preferred language and default track', () => {
  const app = setup();
  app.run(`state.audioFormats = [
    { id: 'en-low', language: 'en-US', is_default_audio: true },
    { id: 'en-high', language: 'en-US', is_default_audio: true },
    { id: 'en-alternate', language: 'en-US' },
    { id: 'fr-high', language: 'fr', is_default_audio: true },
    { id: 'en-video', language: 'en-US', is_default_audio: true, is_video: true }
  ]; state.config.preferred_audio_language = 'en'; selectBestAudioFormat()`);
  assert.equal(app.element('audio-format').value, 'en-high');
  app.run(`state.config.preferred_audio_quality = 'low'; selectBestAudioFormat()`);
  assert.equal(app.element('audio-format').value, 'en-low');
  app.run(`state.audioFormats = [{ id: 'only' }]; selectBestAudioFormat()`);
  assert.equal(app.element('audio-format').value, 'only');
});

test('audio quality is saved and passed to downloads without overriding manual format', async () => {
  const app = setup();
  await app.run(`saveConfig({ preferred_audio_quality: 'low' })`);
  assert.equal(app.calls.at(-1).args.config.preferred_audio_quality, 'low');
  app.run(`state.formatsUrl = 'https://example.com/a'`);
  app.element('audio-format').value = 'manual';
  await app.run('startDownload()');
  assert.equal(app.calls.at(-1).args.audioQuality, 'low');
  assert.equal(app.calls.at(-1).args.audioFormat, 'manual');
});

test('format tables display markup as text in every metadata column', () => {
  const app = setup();
  app.run(`renderTable('video-format-table', 'Video <formats>', [{
    id: '<b>137</b>', extension: 'a&b', resolution: '"quoted"',
    description: "<img src=x onerror='alert(1)'>"
  }], ['id', 'extension', 'resolution', 'description'])`);
  const html = app.element('video-format-table').innerHTML;
  assert.ok(!html.includes('<img'));
  assert.ok(!html.includes('<b>137'));
  assert.ok(html.includes('&lt;b&gt;137&lt;/b&gt;'));
  assert.ok(html.includes('a&amp;b'));
  assert.ok(html.includes('&quot;quoted&quot;'));
  assert.ok(html.includes('&#39;alert(1)&#39;'));
  assert.ok(html.includes('Video &lt;formats&gt;'));
});

test('format tables identify their purpose and column headers', () => {
  const app = setup();
  app.run(`state.videoFormats = [{ id: '137', extension: 'mp4', resolution: '1920x1080', description: 'video' }]; renderFormatTables()`);
  const html = app.element('video-format-table').innerHTML;
  assert.match(html, /<caption class="visually-hidden">Available video formats<\/caption>/);
  assert.match(html, /<th scope="col">resolution<\/th>/);
});

test('live progress updates while downloading and late updates cannot overwrite completion', async () => {
  let complete;
  const app = setup(new Promise(resolve => { complete = resolve; }));
  app.run(`state.formatsUrl = 'https://example.com/a'`);
  const downloading = app.run('startDownload()');
  const channel = app.calls.at(-1).args.onProgress;
  channel.onmessage('[download] 25% at 2MiB/s ETA 00:30');
  assert.match(app.element('status').textContent, /25%/);
  assert.equal(app.element('download-btn').disabled, false);
  assert.equal(app.element('fetch-btn').disabled, false);
  channel.onmessage('[ExtractAudio] Destination: test.mp3');
  assert.match(app.element('status').textContent, /ExtractAudio/);
  complete();
  await downloading;
  channel.onmessage('[download] 100%');
  assert.equal(app.element('status').textContent, 'Download completed successfully');
  assert.equal(app.element('download-btn').disabled, false);
});

test('failed download keeps its error after late progress', async () => {
  let fail;
  const app = setup(new Promise((resolve, reject) => { fail = reject; }));
  app.run(`state.formatsUrl = 'https://example.com/a'`);
  const downloading = app.run('startDownload()');
  const channel = app.calls.at(-1).args.onProgress;
  fail('Download failed: conversion error');
  await downloading;
  channel.onmessage('[download] 100%');
  assert.match(app.element('status').textContent, /conversion error/);
  assert.equal(app.element('download-btn').disabled, false);
});

test('cancel waits for stopped download, ignores progress, and restores controls', async () => {
  let finish;
  const app = setup(new Promise(resolve => { finish = resolve; }));
  app.run(`state.formatsUrl = 'https://example.com/a'`);
  const running = app.run('startDownload()');
  const request = app.calls.at(-1).args;
  assert.equal(app.element('cancel-btn').disabled, true);
  request.onProgress.onmessage('Starting download...');
  assert.equal(app.element('cancel-btn').disabled, false);
  await app.run('cancelDownload()');
  assert.equal(app.calls.at(-1).args.downloadId, request.downloadId);
  request.onProgress.onmessage('[download] 75%');
  assert.equal(app.element('status').textContent, 'Cancelling download...');
  assert.equal(app.element('download-btn').disabled, false);
  await app.run('cancelDownload()');
  assert.equal(app.calls.filter(c => c.command === 'cancel_download').length, 1);
  finish('cancelled');
  await running;
  assert.match(app.element('status').textContent, /Download cancelled/);
  assert.equal(app.element('cancel-btn').style.display, 'none');
  assert.equal(app.element('download-btn').disabled, false);
  await app.run('startDownload()');
  assert.equal(app.calls.filter(c => c.command === 'download').length, 2);
});

test('completion wins when cancel arrives too late', async () => {
  let finish;
  const app = setup(new Promise(resolve => { finish = resolve; }), false);
  app.run(`state.formatsUrl = 'https://example.com/a'`);
  const running = app.run('startDownload()');
  await app.run('cancelDownload()');
  finish('completed');
  await running;
  assert.equal(app.element('status').textContent, 'Download completed successfully');
});

test('finishing MP3 checks replaces cancellation status and keeps cancel disabled during tagging', async () => {
  let finish, rejectCancel;
  const app = setup(new Promise(resolve => { finish = resolve; }),
    new Promise((resolve, reject) => { rejectCancel = reject; }));
  app.run(`document.querySelector = () => ({ value: 'audio_only' })`);
  const running = app.run('startDownload()');
  await new Promise(resolve => setImmediate(resolve));
  const request = app.calls.find(call => call.command === 'download').args;
  request.onProgress.onmessage('Starting download...');
  const cancelling = app.run('cancelDownload()');
  request.onProgress.onmessage('Finishing automatic MP3 checks…');
  request.onProgress.onmessage('Identifying track by sound…');
  rejectCancel('Already finished');
  await cancelling;
  assert.equal(app.element('status').textContent, 'Finishing automatic MP3 checks…');
  assert.equal(app.element('cancel-btn').disabled, true);
  await app.run('cancelDownload()');
  assert.equal(app.calls.filter(call => call.command === 'cancel_download').length, 1);
  finish('cancelled');
  await running;
  assert.match(app.element('status').textContent, /Download cancelled/);
});

test('failed cancellation can be retried while the download remains active', async () => {
  let finish, rejectCancel;
  const app = setup(new Promise(resolve => { finish = resolve; }), new Promise((resolve, reject) => { rejectCancel = reject; }));
  app.run(`state.formatsUrl = 'https://example.com/a'`);
  const running = app.run('startDownload()');
  const cancelling = app.run('cancelDownload()');
  rejectCancel('command unavailable');
  await cancelling;
  assert.equal(app.element('cancel-btn').disabled, false);
  assert.match(app.element('status').textContent, /Could not cancel/);
  finish('completed');
  await running;
});


test('queue captures settings and starts jobs one at a time', async () => {
  const resolvers = [];
  const app = setup(() => new Promise(resolve => resolvers.push(resolve)));
  app.run(`state.formatsUrl = 'https://example.com/a';
  document.getElementById('video-format').value = '137';
  document.getElementById('audio-format').value = '140'`);
  const first = app.run('startDownload()');
  app.element('url').value = 'https://example.com/b';
  app.run(`document.querySelector = () => ({ value: 'audio_only' })`);
  await app.run('startDownload()');
  assert.equal(app.calls.filter(call => call.command === 'download').length, 1);
  assert.match(app.element('queue-list').innerHTML, /example\.com\/b/);
  assert.equal(app.element('queue-feedback').textContent, 'Added to queue.');
  resolvers[0]('completed');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(app.calls.filter(call => call.command === 'download').length, 2);
  const second = app.calls.filter(call => call.command === 'download')[1].args;
  assert.equal(second.url, 'https://example.com/b');
  assert.equal(second.downloadType, 'audio_only');
  resolvers[1]('completed');
  await first;
});

test('queued jobs can be removed before they start', async () => {
  let finish;
  const app = setup(new Promise(resolve => { finish = resolve; }));
  app.run(`state.formatsUrl = 'https://example.com/a'`);
  const running = app.run('startDownload()');
  app.element('url').value = 'https://example.com/b';
  app.run(`document.querySelector = () => ({ value: 'audio_only' })`);
  await app.run('startDownload()');
  const queuedId = app.run('state.downloadQueue[0].queueId');
  app.run(`removeQueuedDownload(${queuedId})`);
  assert.equal(app.run('state.downloadQueue.length'), 0);
  finish('completed');
  await running;
  assert.equal(app.calls.filter(call => call.command === 'download').length, 1);
});

test('subtitle controls are captured in a queued video job', async () => {
  const app = setup('completed');
  app.run(`state.formatsUrl = 'https://example.com/a';
    document.getElementById('video-format').value = '137';
    document.getElementById('audio-format').value = '140';
    document.getElementById('download-subtitles').checked = true;
    document.getElementById('subtitle-source').value = 'automatic';
    document.getElementById('subtitle-languages').value = 'fr.*,en.*';
    document.getElementById('embed-subtitles').checked = false`);
  await app.run('startDownload()');
  const request = app.calls.find(call => call.command === 'download').args;
  assert.equal(request.subtitles.enabled, true);
  assert.equal(request.subtitles.source, 'automatic');
  assert.equal(request.subtitles.languages, 'fr.*,en.*');
  assert.equal(request.subtitles.embed, false);
});

test('subtitle options are hidden in audio-only mode', () => {
  const app = setup();
  app.run(`document.querySelector = () => ({ value: 'audio_only' }); updateDownloadTypeUI()`);
  assert.equal(app.element('subtitle-section').style.display, 'none');
});

test('thumbnail and metadata choices are captured in a queued job', async () => {
  const app = setup('completed');
  app.run(`state.formatsUrl = 'https://example.com/a';
    document.getElementById('video-format').value = '137';
    document.getElementById('audio-format').value = '140';
    document.getElementById('embed-thumbnail').checked = true;
    document.getElementById('save-thumbnail').checked = false;
    document.getElementById('embed-metadata').checked = true`);
  await app.run('startDownload()');
  const extras = app.calls.find(call => call.command === 'download').args.mediaExtras;
  assert.deepEqual(
    JSON.parse(JSON.stringify(extras)),
    { embedThumbnail: true, saveThumbnail: false, embedMetadata: true }
  );
});

test('browser cookies are used for format fetching and the queued download', async () => {
  const app = setup('completed');
  app.element('cookie-source').value = 'browser';
  app.element('cookie-browser').value = 'firefox';
  const fetching = app.run('fetchFormats()');
  const fetchCall = app.calls.find(call => call.command === 'fetch_formats');
  assert.equal(fetchCall.args.cookies.source, 'browser');
  assert.equal(fetchCall.args.cookies.browser, 'firefox');
  app.resolveFetch(formats);
  await fetching;
  await app.run('startDownload()');
  const downloadCall = app.calls.find(call => call.command === 'download');
  assert.equal(downloadCall.args.cookies.browser, 'firefox');
});

test('cookie source displays only its relevant controls', () => {
  const app = setup();
  app.element('cookie-source').value = 'file';
  app.run('updateCookieUI()');
  assert.equal(app.element('cookie-file-row').hidden, false);
  assert.equal(app.element('cookie-browser-row').hidden, true);
});


test('tab switch shows one accessible application section at a time', () => {
  const app = setup();
  app.run(`switchTab('options-panel')`);
  assert.equal(app.element('download-panel').hidden, true);
  assert.equal(app.element('options-panel').hidden, false);
});

const historyRecord = {
  timestamp_ms: Date.UTC(2026, 0, 2, 15, 17),
  status: 'success',
  title: '<img onerror="alert(1)">',
  channel: 'String & Co.',
  playlist_title: 'First <playlist>',
  playlist_url: 'https://example.com/list?list=abc',
  video_url: 'https://example.com/watch?v=one&list=abc',
  output_path: '/Music/One.mp3',
};

test('keyboard navigation opens history and displays escaped metadata and complete output paths', async () => {
  const app = setup(null, null, [], { history: () => [historyRecord] });
  app.start();
  app.element('download-tab').listeners.keydown({ key: 'ArrowRight', preventDefault() {} });
  await new Promise(setImmediate);
  assert.equal(app.element('history-tab').focused, true);
  assert.equal(app.element('history-tab').tabIndex, 0);
  assert.equal(app.element('download-tab').tabIndex, -1);
  assert.equal(app.element('history-panel').hidden, false);
  const html = app.element('history-list').innerHTML;
  assert.doesNotMatch(html, /<img|<playlist>/);
  assert.match(html, /&lt;img/);
  assert.match(html, /&lt;playlist&gt;/);
  assert.match(html, /String &amp; Co./);
  assert.match(html, /2026-01-02T15:17:00.000Z/);
  assert.match(html, /Successful/);
  assert.ok(html.includes('/Music/One.mp3'));
  assert.match(html, /watch\?v=one&amp;list=abc/);
  assert.match(html, /list\?list=abc/);
});

test('history filters, pages and copies the exact selected URL after filtering', async () => {
  const records = Array.from({ length: 51 }, () => historyRecord);
  records.push({ ...historyRecord, status: 'failed', title: null, channel: null,
    playlist_title: null, playlist_url: null, output_path: null, video_url: 'https://example.com/missing' });
  const app = setup(null, null, [], { history: () => records });
  app.start();
  await app.run('historyView.refresh()');
  assert.equal(app.element('history-more').hidden, false);
  assert.match(app.element('history-status').textContent, /50 of 52/);
  app.element('history-more').listeners.click();
  assert.equal(app.element('history-more').hidden, true);
  assert.match(app.element('history-status').textContent, /52 of 52/);
  app.element('history-filter').value = 'failed';
  app.element('history-filter').listeners.change();
  assert.match(app.element('history-list').innerHTML, /Failed/);
  assert.doesNotMatch(app.element('history-list').innerHTML, /Copy playlist URL/);
  const event = { target: { closest: () => ({ dataset: { copy: 'video_url', index: '0' } }) } };
  const lastCopy = () => app.calls.filter(call => call.command === 'plugin:clipboard-manager|write_text').at(-1).args.text;
  await app.element('history-list').listeners.click(event);
  assert.equal(lastCopy(), 'https://example.com/missing');
  app.element('history-filter').value = '';
  app.element('history-search').value = 'PLAYLIST';
  app.element('history-search').listeners.input();
  assert.match(app.element('history-status').textContent, /50 of 51/);
  event.target.closest = () => ({ dataset: { copy: 'playlist_url', index: '0' } });
  await app.element('history-list').listeners.click(event);
  assert.equal(lastCopy(), historyRecord.playlist_url);
  app.element('history-search').value = 'other';
  app.element('history-search').listeners.input();
  assert.equal(app.element('history-list').hidden, true);
  assert.match(app.element('history-status').textContent, /No downloads match/);
});

test('late history responses cannot overwrite current results and read errors remain visible', async () => {
  let finish;
  let first = true;
  const app = setup(null, null, [], {
    history: () => {
      if (first) {
        first = false;
        return new Promise(resolve => { finish = resolve; });
      }
      return [{ ...historyRecord, status: 'cancelled' }];
    },
  });
  const firstRequest = app.run('historyView.refresh()');
  await app.run('historyView.refresh()');
  finish([]);
  await firstRequest;
  assert.match(app.element('history-list').innerHTML, /Cancelled/);
  const failed = setup(null, null, [], { history: () => { throw new Error('unavailable'); } });
  failed.start();
  await failed.run('historyView.refresh()');
  failed.element('history-search').listeners.input();
  assert.match(failed.element('history-status').textContent, /Could not load history/);
  assert.equal(failed.element('history-clear').disabled, false);
});

test('a history read error permits a confirmed reset while a valid empty history disables clearing', async () => {
  const app = setup(null, null, [], {
    history: () => { throw new Error('invalid history'); },
    confirm: () => 'Clear History',
  });
  app.start();
  await app.run('historyView.refresh()');
  const clear = app.element('history-clear');
  await clear.listeners.click();
  assert.equal(app.calls.filter(call => call.command === 'clear_history').length, 1);
  assert.match(app.element('history-status').textContent, /history is empty/);
  assert.equal(clear.disabled, true);
  const empty = setup();
  await empty.run('historyView.refresh()');
  assert.equal(empty.element('history-clear').disabled, true);
});

test('an existing output is marked skipped and retains its location', async () => {
  const app = setup(null, null, [], { history: () => [historyRecord, { ...historyRecord, status: 'skipped' }] });
  app.start();
  await app.run('historyView.refresh()');
  app.element('history-filter').value = 'skipped';
  app.element('history-filter').listeners.change();
  const html = app.element('history-list').innerHTML;
  assert.match(html, /Skipped/);
  assert.doesNotMatch(html, /Successful/);
  assert.ok(html.includes('/Music/One.mp3'));
});

test('a playlist failure before extraction still shows its URL and result', async () => {
  const record = { ...historyRecord, status: 'failed', title: null, channel: null,
    playlist_title: null, video_url: null, output_path: null };
  const app = setup(null, null, [], { history: () => [record] });
  await app.run('historyView.refresh()');
  const html = app.element('history-list').innerHTML;
  assert.match(html, /Untitled playlist/);
  assert.match(html, /Failed/);
  assert.match(html, /Copy playlist URL/);
  assert.match(html, /No output path recorded/);
  assert.doesNotMatch(html, /Copy video URL|undefined|null/);
});

test('a playlist item with no title is identified by its original position', async () => {
  const record = { ...historyRecord, status: 'failed', playlist_index: 12,
    title: null, video_url: null, output_path: null };
  const app = setup(null, null, [], { history: () => [record] });
  await app.run('historyView.refresh()');
  const html = app.element('history-list').innerHTML;
  assert.match(html, /Playlist item 12/);
  assert.match(html, /First &lt;playlist&gt;/);
  assert.match(html, /Copy playlist URL/);
});

test('clearing history requires explicit confirmation and is blocked during downloads', async () => {
  let answer = 'Cancel';
  const app = setup(null, null, [], { history: () => [historyRecord], confirm: () => answer });
  app.start();
  await app.run('historyView.refresh()');
  const clear = app.element('history-clear');
  await clear.listeners.click();
  assert.equal(app.calls.some(call => call.command === 'clear_history'), false);
  answer = 'Clear History';
  app.run('historyView.setDownloading(true)');
  assert.equal(clear.disabled, true);
  await clear.listeners.click();
  assert.equal(app.calls.some(call => call.command === 'clear_history'), false);
  app.run('historyView.setDownloading(false)');
  await clear.listeners.click();
  assert.equal(app.calls.filter(call => call.command === 'clear_history').length, 1);
  assert.equal(app.element('history-list').hidden, true);
  assert.equal(clear.disabled, true);
});

test('a history write warning is separate from download status and the open tab refreshes on completion', async () => {
  const app = setup(args => {
    args.onHistoryError.onmessage('History service unavailable');
    return 'completed';
  }, null, [], { history: () => [historyRecord] });
  app.element('history-panel').hidden = false;
  app.run("state.formatsUrl = 'https://example.com/a'");
  await app.run('startDownload()');
  assert.match(app.element('status').textContent, /completed successfully/);
  assert.match(app.element('history-warning').textContent, /could not be saved/);
  assert.equal(app.element('history-warning').hidden, false);
  assert.match(app.element('history-list').innerHTML, /Successful/);
});

test('tabbed layout keeps every application control uniquely addressable', () => {
  const html = fs.readFileSync('frontend/index.html', 'utf8');
  for (const id of ['download-panel', 'options-panel', 'history-panel', 'history-tab', 'history-search', 'history-filter', 'history-list', 'history-more', 'history-refresh', 'history-clear', 'url', 'output-dir', 'subtitle-section', 'cookie-source', 'queue-list', 'status']) {
    assert.equal((html.match(new RegExp(`id="${id}"`, 'g')) || []).length, 1, `${id} should appear once`);
  }
});

test('a format timeout returns the spinner and controls to their idle state', async () => {
  const app = setup();
  const result = app.run('fetchFormats()');
  assert.equal(app.element('fetch-btn').disabled, true);
  app.rejectFetch('Format lookup timed out. Try fetching formats again.');
  await result;
  assert.match(app.element('status').textContent, /timed out/);
  assert.equal(app.element('fetch-btn').disabled, false);
  assert.equal(app.element('download-btn').disabled, false);
  assert.equal(app.element('spinner').style.display, 'none');
});

test('concurrent settings edits are saved serially without losing the latest values', async () => {
  let releaseFirst;
  let startFirst;
  const firstStarted = new Promise(resolve => { startFirst = resolve; });
  const firstWait = new Promise(resolve => { releaseFirst = resolve; });
  const saved = [];
  const app = setup(undefined, undefined, [], {
    async save(config) {
      saved.push([config.theme, config.preferred_audio_quality]);
      if (saved.length === 1) {
        startFirst();
        await firstWait;
      }
    },
  });
  const first = app.run("saveConfig({ theme: 'dark' })");
  await firstStarted;
  const second = app.run("saveConfig({ preferred_audio_quality: 'low' })");
  await Promise.resolve();
  assert.deepEqual(saved, [['dark', 'high']]);
  releaseFirst();
  await Promise.all([first, second]);
  assert.deepEqual(saved, [['dark', 'high'], ['dark', 'low']]);
});

test('Options shows save failures, then clears the error after retry', async () => {
  let attempts = 0;
  const app = setup(undefined, undefined, [], {
    save() {
      if (++attempts === 1) throw new Error('disk full');
    },
  });
  await app.run("saveConfig({ theme: 'dark' })");
  assert.match(app.element('config-status').textContent, /disk full/);
  assert.equal(app.element('config-status').hidden, false);
  assert.equal(app.element('retry-config-save').hidden, false);
  await app.run('saveConfig({})');
  assert.equal(app.element('config-status').hidden, true);
  assert.equal(app.element('retry-config-save').hidden, true);
});

test('a load failure remains visible and stops the app from overwriting saved preferences', async () => {
  const app = setup(undefined, undefined, [], {
    load() { throw new Error('invalid JSON'); },
  });
  await app.run('configReady = loadConfig()');
  await app.run("saveConfig({ theme: 'dark' })");
  assert.match(app.element('config-status').textContent, /session only/);
  assert.match(app.element('config-status').textContent, /invalid JSON/);
  assert.equal(app.element('retry-config-save').hidden, true);
  assert.equal(app.calls.some(call => call.command === 'save_config'), false);
  assert.equal(app.run('state.config.theme'), 'dark');
});

test('early preferences survive a slow startup read and merge with saved settings', async () => {
  let finishLoad;
  const waiting = new Promise(resolve => { finishLoad = resolve; });
  const saved = [];
  const app = setup(undefined, undefined, [], {
    load: () => waiting,
    save: config => saved.push(config),
  });
  const read = app.run('configReady = loadConfig()');
  const early = app.run("saveConfig({ theme: 'light', output_dir: '' })");
  finishLoad({
    theme: 'dark', output_dir: '/tmp/previous', preferred_audio_language: 'es',
    automatic_ytdlp_updates: false,
  });
  await Promise.all([read, early]);
  assert.equal(app.element('theme').value, 'light');
  assert.equal(app.element('output-dir').value, '');
  assert.equal(saved.length, 1);
  assert.equal(saved[0].theme, 'light');
  assert.equal(saved[0].preferred_audio_language, 'es');
  assert.equal(saved[0].output_dir, '');
});

test('startup hydration does not erase output-folder text typed before blur', async () => {
  let finishLoad;
  const waiting = new Promise(resolve => { finishLoad = resolve; });
  const saved = [];
  const app = setup(undefined, undefined, [], {
    load: () => waiting,
    save: config => saved.push(config),
  });
  app.start();
  const folder = app.element('output-dir');
  folder.value = '/tmp/typing draft ';
  folder.listeners.input({ target: folder });
  finishLoad({ output_dir: '/tmp/saved', automatic_ytdlp_updates: false });
  await app.run('configReady');
  assert.equal(folder.value, '/tmp/typing draft ');
  assert.equal(saved.length, 0);

  folder.listeners.change({ target: folder });
  await app.run('configSaveTail');
  assert.equal(saved.length, 1);
  assert.equal(saved[0].output_dir, '/tmp/typing draft');
});

test('audio-only download uses the saved language without fetching formats', async () => {
  const app = setup('completed');
  app.run(`document.querySelector = () => ({ value: 'audio_only' })`);
  await app.run(`saveConfig({ preferred_audio_language: 'es' })`);
  await app.run('startDownload()');
  const request = app.calls.find(call => call.command === 'download').args;
  assert.equal(request.audioLanguage, 'es');
  assert.equal(request.audioFormat, null);
  assert.equal(app.calls.some(call => call.command === 'fetch_formats'), false);
});

test('downloads always receive a music channel and wait for saved tagging preferences for MP3s', async () => {
  let finishLoading;
  const pending = new Promise((resolve) => { finishLoading = resolve; });
  const app = setup('completed', null, [], { load: () => pending });
  app.run(fs.readFileSync('frontend/music.js', 'utf8'));
  app.start();
  app.element('music-key').value = 'test-session';
  app.element('music-user-key').value = 'test-user';
  app.run(`document.querySelector = () => ({ value: 'audio_only' })`);
  const first = app.run('startDownload()');
  assert.equal(app.calls.some(call => call.command === 'download'), false);
  finishLoading({ auto_music_tag: true, automatic_ytdlp_updates: false });
  await first;
  const mp3 = app.calls.find(call => call.command === 'download').args;
  assert.equal(mp3.autoMusicTag, true);
  assert.equal(mp3.musicSessionKey, 'test-session');
  assert.equal(mp3.musicSessionUserKey, 'test-user');
  mp3.onMusic.onmessage({ path: '/library/file.mp3', state: 'review', message: 'Multiple albums' });
  assert.equal(app.element('music-count').textContent, '1');
  await app.run(`runQueuedDownload({ url: 'https://example.com/b', outputDir: '/tmp', downloadType: 'video_audio' })`);
  const video = app.calls.filter(call => call.command === 'download')[1].args;
  assert.equal(video.autoMusicTag, false);
  assert.equal(video.musicSessionKey, '');
  assert.equal(video.musicSessionUserKey, '');
  assert.equal(typeof video.onMusic.onmessage, 'function');
  assert.doesNotMatch(JSON.stringify(app.calls.filter(call => call.command === 'save_config')), /test-session|test-user/);
});
