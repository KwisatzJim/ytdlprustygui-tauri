const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

test("history shows escaped errors, searches their text and supports older records", async () => {
  const fields = new Map();
  function element(id) {
    if (!fields.has(id)) fields.set(id, { value: "", addEventListener() {} });
    return fields.get(id);
  }
  const failure = { status: "failed", timestamp_ms: 123 };
  const context = vm.createContext({
    document: { getElementById: element },
    invoke: async () => [
      { ...failure, error: "HTTP Error 403: <blocked>" },
      { ...failure, title: "Older record" },
    ],
  });
  const app = fs.readFileSync("frontend/main.js", "utf8");
  vm.runInContext(app.match(/function escapeHtml\(value\) \{[\s\S]*?\n\}/)[0], context);
  vm.runInContext(fs.readFileSync("frontend/history.js", "utf8"), context);
  await vm.runInContext("historyView.refresh()", context);
  assert.match(element("history-list").innerHTML, /HTTP Error 403: &lt;blocked&gt;/);
  assert.doesNotMatch(element("history-list").innerHTML, /<blocked>/);
  assert.match(element("history-list").innerHTML, /No error details recorded/);
  element("history-search").value = "blocked";
  await vm.runInContext("historyView.refresh()", context);
  assert.doesNotMatch(element("history-list").innerHTML, /Older record/);
  assert.match(element("history-status").textContent, /Showing 1 of 1 record/);
});
