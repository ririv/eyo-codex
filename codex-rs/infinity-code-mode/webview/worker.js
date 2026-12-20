(() => {
  "use strict";

  const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
  const pendingTools = new Map();
  let nextToolId = 1;
  let execution = null;

  globalThis.console = undefined;
  globalThis.fetch = undefined;
  globalThis.XMLHttpRequest = undefined;
  globalThis.WebSocket = undefined;
  globalThis.EventSource = undefined;
  globalThis.importScripts = undefined;

  function send(kind, value = {}) {
    postMessage({ kind, ...value });
  }

  function serializeText(value) {
    if (typeof value === "string") return value;
    if (value === undefined) return "undefined";
    const json = JSON.stringify(value);
    return json === undefined ? String(value) : json;
  }

  function cloneSerializable(value) {
    const json = JSON.stringify(value);
    if (json === undefined) throw new TypeError("Only JSON-serializable values can be stored");
    return JSON.parse(json);
  }

  function imageItem(value, detail) {
    const source = typeof value === "string" ? { image_url: value } : value;
    const imageUrl = source?.image_url ??
      (source?.type === "image" ? `data:${source.mimeType};base64,${source.data}` : null);
    if (typeof imageUrl !== "string" || !imageUrl.startsWith("data:")) {
      throw new TypeError("image expects a data URL or image content item");
    }
    return {
      type: "input_image",
      image_url: imageUrl,
      detail: detail ?? source?._meta?.["codex/imageDetail"] ?? null,
    };
  }

  function audioItem(value) {
    const source = typeof value === "string" ? { audio_url: value } : value;
    const audioUrl = source?.audio_url ??
      (source?.type === "audio" ? `data:${source.mimeType};base64,${source.data}` : null);
    if (typeof audioUrl !== "string" || !audioUrl.startsWith("data:")) {
      throw new TypeError("audio expects a data URL or audio content item");
    }
    return { type: "input_audio", audio_url: audioUrl };
  }

  function invokeTool(definition, input) {
    const runtimeToolCallId = `tool-${nextToolId++}`;
    return new Promise((resolve, reject) => {
      pendingTools.set(runtimeToolCallId, { resolve, reject });
      send("invoke_tool", {
        invocation: {
          cell_id: execution.cellId,
          runtime_tool_call_id: runtimeToolCallId,
          tool_name: definition.tool_name,
          tool_kind: definition.kind,
          input: input === undefined ? null : input,
        },
      });
    });
  }

  function buildRuntime(request, storedValues) {
    const storedValueWrites = Object.create(null);
    const tools = Object.create(null);
    for (const definition of request.enabled_tools) {
      tools[definition.name] = (input) => invokeTool(definition, input);
    }
    const allTools = request.enabled_tools.map((definition) => ({
      name: definition.name,
      description: definition.description,
    }));
    const helpers = {
      tools,
      ALL_TOOLS: allTools,
      text(value) {
        send("content_item", { item: { type: "input_text", text: serializeText(value) } });
      },
      image(value, detail) {
        send("content_item", { item: imageItem(value, detail) });
      },
      audio(value) {
        send("content_item", { item: audioItem(value) });
      },
      generatedImage(value) {
        send("content_item", { item: imageItem(value, null) });
        if (typeof value?.output_hint === "string") {
          send("content_item", {
            item: { type: "input_text", text: value.output_hint },
          });
        }
      },
      store(key, value) {
        const cloned = cloneSerializable(value);
        storedValues[String(key)] = cloned;
        storedValueWrites[String(key)] = cloned;
      },
      load(key) {
        const value = storedValues[String(key)];
        return value === undefined ? undefined : cloneSerializable(value);
      },
      notify(value) {
        const text = serializeText(value);
        if (!text.trim()) throw new TypeError("notify expects non-empty text");
        send("notify", { call_id: request.tool_call_id, text });
      },
      yield_control() {
        send("yield");
      },
      exit() {
        throw EXIT_SENTINEL;
      },
    };
    return { helpers, storedValueWrites };
  }

  const EXIT_SENTINEL = Object.freeze({ exit: true });

  async function execute(message) {
    execution = { cellId: message.cell_id };
    const storedValues = cloneSerializable(message.stored_values);
    const runtime = buildRuntime(message.request, storedValues);
    const names = Object.keys(runtime.helpers);
    const values = names.map((name) => runtime.helpers[name]);
    let errorText = null;
    try {
      const fn = new AsyncFunction(...names, `"use strict";\n${message.request.source}`);
      await fn(...values);
    } catch (error) {
      if (error !== EXIT_SENTINEL) {
        errorText = error instanceof Error ? `${error.name}: ${error.message}` : String(error);
      }
    }
    send("result", {
      stored_value_writes: runtime.storedValueWrites,
      error_text: errorText,
    });
  }

  onmessage = (event) => {
    const message = event.data;
    if (message.kind === "execute") {
      void execute(message);
      return;
    }
    if (message.kind === "tool_result" || message.kind === "tool_error") {
      const pending = pendingTools.get(message.runtime_tool_call_id);
      if (!pending) return;
      pendingTools.delete(message.runtime_tool_call_id);
      if (message.kind === "tool_result") pending.resolve(message.result);
      else pending.reject(new Error(message.error_text));
    }
  };
})();
