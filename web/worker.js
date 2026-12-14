import init, { HeartsEngine } from "./pkg/hearts_wasm.js";

let engine = null;
let wasmInitPromise = null;
let queue = Promise.resolve();

function ensureWasm() {
  if (!wasmInitPromise) {
    wasmInitPromise = init().catch((err) => {
      wasmInitPromise = null;
      throw err;
    });
  }
  return wasmInitPromise;
}

async function handleMessage(event) {
  let id;
  try {
    if (!event.data || typeof event.data !== "object") {
      throw new Error("Malformed worker message");
    }
    const { id: msgId, cmd, args = {} } = event.data;
    id = msgId;
    await ensureWasm();
    if (cmd !== "init" && !engine) {
      throw new Error("Engine not initialized");
    }
    let result;
    switch (cmd) {
      case "init": {
        const seed = args.seed != null ? BigInt(args.seed) : undefined;
        if (engine) {
          engine.free();
          engine = null;
        }
        engine = new HeartsEngine(seed, args.difficulty || "normal");
        result = JSON.parse(engine.state_json());
        break;
      }
      case "new_match": {
        const seed = args.seed != null ? BigInt(args.seed) : undefined;
        result = JSON.parse(engine.new_match(seed, args.difficulty || "normal"));
        break;
      }
      case "restart_round":
        result = JSON.parse(engine.restart_round());
        break;
      case "set_difficulty":
        result = JSON.parse(engine.set_difficulty(args.difficulty));
        break;
      case "set_seat_difficulty":
        result = JSON.parse(engine.set_seat_difficulty(args.seat, args.difficulty));
        break;
      case "set_human_seat":
        result = JSON.parse(engine.set_human_seat(args.seat ?? undefined));
        break;
      case "set_think_limit_ms":
        result = JSON.parse(engine.set_think_limit_ms(args.ms >>> 0));
        break;
      case "state":
        result = JSON.parse(engine.state_json());
        break;
      case "suggest_pass":
        result = JSON.parse(engine.suggest_pass(args.seat || "south"));
        break;
      case "submit_pass":
        result = JSON.parse(engine.submit_pass(JSON.stringify(args.cards)));
        break;
      case "auto_pass_all":
        result = JSON.parse(engine.auto_pass_all());
        break;
      case "play_card":
        result = JSON.parse(engine.play_card(args.card));
        break;
      case "step_bot":
        result = JSON.parse(engine.step_bot());
        break;
      case "finish_round":
        result = JSON.parse(engine.finish_round());
        break;
      case "explain_seat":
        result = JSON.parse(
          engine.explain_seat(args.seat, args.difficulty || undefined)
        );
        break;
      case "export_snapshot":
        result = engine.export_snapshot();
        break;
      case "import_snapshot":
        result = JSON.parse(engine.import_snapshot(args.json));
        break;
      case "weights_info":
        result = JSON.parse(engine.weights_info());
        break;
      default:
        throw new Error(`Unknown worker command: ${cmd}`);
    }
    self.postMessage({ id, ok: true, result });
  } catch (err) {
    self.postMessage({
      id,
      ok: false,
      error: err instanceof Error ? err.message : String(err),
    });
  }
}

self.onmessage = (event) => {
  queue = queue.then(() => handleMessage(event));
};
