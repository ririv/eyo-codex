(() => {
  "use strict";

  const sessions = new Map();
  // 宿主注入同一传输端口；运行时不依赖 Android 或 WKWebView 的消息 API。
  const bridge = globalThis.InfinityCodeModeBridge;

  function emit(message) {
    bridge.postMessage(JSON.stringify(message));
  }

  function response(requestId, value) {
    emit({ kind: "response", request_id: requestId, response: value });
  }

  function failure(requestId, error) {
    emit({
      kind: "error",
      request_id: requestId,
      error_text: error instanceof Error ? error.message : String(error),
    });
  }

  function requiredSession(sessionId) {
    const session = sessions.get(sessionId);
    if (!session) throw new Error(`unknown Code Mode session id: ${sessionId}`);
    return session;
  }

  function runtimeResponse(kind, cell, contentItems, errorText) {
    const body = {
      cell_id: cell.id,
      content_items: contentItems,
      code_mode_host_duration: null,
    };
    if (kind === "Result") body.error_text = errorText ?? null;
    return { [kind]: body };
  }

  function missingCell(cellId) {
    return {
      Result: {
        cell_id: cellId,
        content_items: [],
        error_text: `exec cell ${cellId} not found`,
        code_mode_host_duration: null,
      },
    };
  }

  function takeOutput(cell) {
    return cell.output.splice(0, cell.output.length);
  }

  function closeCell(session, cell) {
    cell.worker.terminate();
    session.cells.delete(cell.id);
    emit({ kind: "cell_closed", session_id: session.id, cell_id: cell.id });
  }

  function finishObserver(session, cell, runtime, removeAfterResponse) {
    const observer = cell.observer;
    if (!observer) {
      cell.terminal = { runtime, removeAfterResponse };
      return;
    }
    clearTimeout(observer.timer);
    cell.observer = null;
    if (observer.responseKind === "runtime") {
      response(observer.requestId, { kind: "runtime", response: runtime });
    } else {
      response(observer.requestId, {
        kind: "wait",
        outcome: { LiveCell: runtime },
      });
    }
    if (removeAfterResponse) closeCell(session, cell);
  }

  function yieldObserver(session, cell) {
    if (!cell.observer || cell.terminal) return;
    finishObserver(
      session,
      cell,
      runtimeResponse("Yielded", cell, takeOutput(cell)),
      false,
    );
  }

  function observe(session, cell, requestId, responseKind, yieldTimeMs) {
    if (cell.observer) throw new Error(`cell ${cell.id} already has an active observer`);
    if (cell.terminal) {
      const terminal = cell.terminal;
      cell.terminal = null;
      cell.observer = { requestId, responseKind, timer: null };
      finishObserver(session, cell, terminal.runtime, terminal.removeAfterResponse);
      return;
    }
    const configuredLimit = session.limits.max_yield_time_ms;
    const timeoutMs = configuredLimit == null
      ? yieldTimeMs
      : Math.min(yieldTimeMs, configuredLimit);
    cell.observer = {
      requestId,
      responseKind,
      timer: setTimeout(() => yieldObserver(session, cell), Math.max(0, timeoutMs)),
    };
  }

  function createCell(session, command, requestId) {
    if (session.cells.has(command.cell_id)) {
      throw new Error(`duplicate Code Mode cell id: ${command.cell_id}`);
    }
    const worker = new Worker("worker.js", { name: command.cell_id });
    const cell = {
      id: command.cell_id,
      worker,
      output: [],
      observer: null,
      terminal: null,
    };
    session.cells.set(cell.id, cell);
    worker.onmessage = (event) => handleWorkerMessage(session, cell, event.data);
    worker.onerror = (event) => {
      finishObserver(
        session,
        cell,
        runtimeResponse("Result", cell, takeOutput(cell), event.message || "worker failed"),
        true,
      );
    };
    const yieldTimeMs = command.request.yield_time_ms ?? 10000;
    observe(session, cell, requestId, "runtime", yieldTimeMs);
    worker.postMessage({
      kind: "execute",
      session_id: session.id,
      cell_id: cell.id,
      request: command.request,
      stored_values: session.storedValues,
    });
  }

  function handleWorkerMessage(session, cell, message) {
    if (session.cells.get(cell.id) !== cell) return;
    switch (message.kind) {
      case "content_item":
        cell.output.push(message.item);
        break;
      case "yield":
        yieldObserver(session, cell);
        break;
      case "invoke_tool":
        emit({
          kind: "invoke_tool",
          session_id: session.id,
          invocation: message.invocation,
        });
        break;
      case "notify":
        emit({
          kind: "notify",
          session_id: session.id,
          call_id: message.call_id,
          cell_id: cell.id,
          text: message.text,
        });
        break;
      case "result":
        Object.assign(session.storedValues, message.stored_value_writes);
        finishObserver(
          session,
          cell,
          runtimeResponse("Result", cell, takeOutput(cell), message.error_text),
          true,
        );
        break;
      default:
        finishObserver(
          session,
          cell,
          runtimeResponse("Result", cell, takeOutput(cell), "unknown worker message"),
          true,
        );
    }
  }

  function handleRequest(requestId, command) {
    switch (command.kind) {
      case "open_session": {
        if (sessions.has(command.session_id)) {
          throw new Error(`duplicate Code Mode session id: ${command.session_id}`);
        }
        sessions.set(command.session_id, {
          id: command.session_id,
          limits: command.limits,
          storedValues: Object.create(null),
          cells: new Map(),
        });
        response(requestId, { kind: "session_opened" });
        break;
      }
      case "execute":
        createCell(requiredSession(command.session_id), command, requestId);
        break;
      case "wait": {
        const session = requiredSession(command.session_id);
        const cell = session.cells.get(command.request.cell_id);
        if (!cell) {
          response(requestId, {
            kind: "wait",
            outcome: { MissingCell: missingCell(command.request.cell_id) },
          });
          break;
        }
        observe(
          session,
          cell,
          requestId,
          "wait",
          command.request.yield_time_ms,
        );
        break;
      }
      case "terminate": {
        const session = requiredSession(command.session_id);
        const cell = session.cells.get(command.cell_id);
        if (!cell) {
          response(requestId, {
            kind: "wait",
            outcome: { MissingCell: missingCell(command.cell_id) },
          });
          break;
        }
        const runtime = runtimeResponse("Terminated", cell, takeOutput(cell));
        if (cell.observer) finishObserver(session, cell, runtime, false);
        response(requestId, { kind: "wait", outcome: { LiveCell: runtime } });
        closeCell(session, cell);
        break;
      }
      case "shutdown": {
        const session = requiredSession(command.session_id);
        for (const cell of [...session.cells.values()]) {
          if (cell.observer) {
            finishObserver(session, cell, runtimeResponse("Terminated", cell, takeOutput(cell)), false);
          }
          closeCell(session, cell);
        }
        sessions.delete(session.id);
        response(requestId, { kind: "session_shutdown" });
        break;
      }
      default:
        throw new Error(`unknown Code Mode command: ${command.kind}`);
    }
  }

  function handleToolResolution(message) {
    const session = requiredSession(message.session_id);
    const cell = session.cells.get(message.cell_id);
    if (!cell) return;
    cell.worker.postMessage(message);
  }

  globalThis.CodeModeHost = Object.freeze({
    accept(messageJson) {
      try {
        const message = JSON.parse(messageJson);
        if (message.kind === "yield_observation") {
          const cell = sessions.get(message.session_id)?.cells.get(message.cell_id);
          // 迟到的抢占信号不能结束同一 cell 的下一次观察。
          if (cell?.observer?.requestId === message.request_id) {
            yieldObserver(requiredSession(message.session_id), cell);
          }
          return;
        }
        if (message.kind === "request") {
          try {
            handleRequest(message.request_id, message.command);
          } catch (error) {
            failure(message.request_id, error);
          }
          return;
        }
        if (message.kind === "tool_result" || message.kind === "tool_error") {
          handleToolResolution(message);
          return;
        }
        throw new Error(`unknown host message: ${message.kind}`);
      } catch (error) {
        emit({ kind: "runtime_failed", error_text: String(error) });
      }
    },
  });
})();
