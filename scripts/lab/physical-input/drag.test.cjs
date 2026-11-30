// Exercise the standalone page's event handlers without moving an OS pointer.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { test } = require("node:test");
const page = fs.readFileSync(path.join(__dirname, "DeskStream-Input-Probe.html"), "utf8");
const script = page.match(/<script id="drag-script">([\s\S]*?)<\/script>/)[1];

function fixture() {
  const handlers = new Map();
  const listen = (type, listener) => handlers.set(type, listener);
  const status = {}, track = {clientWidth: 320};
  const handle = {
    style: {}, offsetWidth: 80,
    get offsetLeft() { return parseInt(this.style.left || "0", 10); },
    addEventListener: listen,
    setPointerCapture(id) { this.capture = id; },
    hasPointerCapture(id) { return this.capture === id; },
    releasePointerCapture() { this.capture = null; },
  };
  const nodes = {"#drag-handle": handle, "#drag-track": track, "#drag-status": status};
  vm.runInNewContext(script, {document: {querySelector: id => nodes[id]}, window: {addEventListener: listen}});
  const send = (type, x, buttons) => handlers.get(type)({
    pointerId: 1, isPrimary: true, clientX: x, button: 0, buttons, preventDefault() {},
  });
  return {handle, status, send};
}

test("drag outside, release and hover leave the handle in its last position", () => {
  const {handle, status, send} = fixture();
  send("pointerdown", 40, 1);
  assert.equal(handle.capture, 1);
  send("pointermove", 580, 1);
  assert.equal(handle.offsetLeft, 240);
  send("pointerup", 580, 0);
  send("lostpointercapture", 580, 0);
  send("pointermove", 85, 0);
  assert.equal(handle.offsetLeft, 240);
  assert.match(status.textContent, /松开后把手稳定.*松开 1 次.*取消 0 次/);
});

test("cancellation and a missing up terminate a drag without a false success", () => {
  for (const [event, expected] of [["pointercancel", "拖动取消"], ["lostpointercapture", "拖动取消"], ["pointermove", "未收到 pointerup"]]) {
    const {handle, status, send} = fixture();
    send("pointerdown", 10, 1);
    send("pointermove", 30, 1);
    send(event, 30, 0);
    send("pointermove", 130, 0);
    assert.equal(handle.offsetLeft, 20);
    assert.ok(status.textContent.includes(expected));
    assert.match(status.textContent, /松开 0 次.*取消 1 次/);
  }
});
