import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";

const source = readFileSync(new URL("../webview/host.js", import.meta.url), "utf8");

function harness() {
  const emitted = [];
  const workers = [];
  const timers = new Map();
  let nextTimer = 0;
  class Worker {
    constructor() { this.sent = []; this.terminated = false; workers.push(this); }
    postMessage(message) { this.sent.push(message); }
    terminate() { this.terminated = true; }
    emit(message) { this.onmessage({ data: message }); }
  }
  const context = {
    Worker,
    InfinityCodeModeBridge: { postMessage: (message) => emitted.push(JSON.parse(message)) },
    setTimeout: (callback) => { timers.set(++nextTimer, callback); return nextTimer; },
    clearTimeout: (id) => timers.delete(id),
  };
  runInNewContext(source, context);
  const accept = (message) => context.CodeModeHost.accept(JSON.stringify(message));
  const request = (id, command) => accept({ kind: "request", request_id: id, command });
  const open = (session = "session") => request(`open-${session}`, { kind: "open_session", session_id: session, limits: {} });
  const execute = (id, cell, session = "session") => request(id, {
    kind: "execute", session_id: session, cell_id: cell, request: { source: "text(1)", yield_time_ms: 10000 },
  });
  const reply = (id) => emitted.find((message) => message.kind === "response" && message.request_id === id)?.response;
  return { emitted, workers, timers, accept, request, open, execute, reply };
}

test("抢占只结束前台观察，输出和后台执行可以继续", () => {
  const h = harness();
  h.open(); h.execute("execute", "cell");
  h.workers[0].emit({ kind: "content_item", item: { type: "input_text", text: "first" } });
  h.accept({ kind: "yield_observation", session_id: "session", cell_id: "cell", request_id: "execute" });
  assert.equal(h.reply("execute").response.Yielded.content_items[0].text, "first");
  assert.equal(h.workers[0].terminated, false);
  h.workers[0].emit({ kind: "content_item", item: { type: "input_text", text: "second" } });
  h.request("wait", { kind: "wait", session_id: "session", request: { cell_id: "cell", yield_time_ms: 10000 } });
  h.workers[0].emit({ kind: "result", stored_value_writes: {}, error_text: null });
  assert.equal(h.reply("wait").outcome.LiveCell.Result.content_items[0].text, "second");
  assert.equal(h.workers[0].terminated, true);
  assert.equal(h.timers.size, 0);
});

test("迟到的抢占不会结束下一次等待", () => {
  const h = harness();
  h.open(); h.execute("execute", "cell");
  const preempt = { kind: "yield_observation", session_id: "session", cell_id: "cell", request_id: "execute" };
  h.accept(preempt);
  h.request("wait", { kind: "wait", session_id: "session", request: { cell_id: "cell", yield_time_ms: 10000 } });
  h.accept(preempt);
  assert.equal(h.reply("wait"), undefined);
  h.accept({ ...preempt, request_id: "wait" });
  assert.ok(h.reply("wait").outcome.LiveCell.Yielded);
});

test("终止和关闭会话会完成仍在等待的请求并清除定时器", () => {
  for (const kind of ["terminate", "shutdown"]) {
    const h = harness();
    h.open(); h.execute("execute", "cell");
    h.request("control", { kind, session_id: "session", cell_id: "cell" });
    assert.ok(h.reply("execute").response.Terminated);
    assert.ok(h.reply("control"));
    assert.equal(h.timers.size, 0);
    assert.equal(h.workers[0].terminated, true);
    assert.equal(h.emitted.filter((message) => message.kind === "cell_closed").length, 1);
    h.workers[0].emit({ kind: "result", stored_value_writes: {}, error_text: null });
    assert.equal(h.emitted.filter((message) => message.kind === "cell_closed").length, 1);
  }
});

test("同会话存储值共享，不同会话隔离", () => {
  const h = harness();
  h.open("first"); h.open("second");
  h.execute("one", "cell-1", "first");
  h.workers[0].emit({ kind: "result", stored_value_writes: { shared: 42 }, error_text: null });
  h.execute("two", "cell-2", "first");
  h.execute("three", "cell-3", "second");
  assert.equal(h.workers[1].sent[0].stored_values.shared, 42);
  assert.equal(h.workers[2].sent[0].stored_values.shared, undefined);
});
