// MDHearts Web UI — talks to the Rust/WASM HeartsEngine running in worker.js

const SEATS = ["north", "east", "south", "west"];
const SEAT_LABEL = { north: "North", east: "East", south: "South", west: "West" };
const SUIT_GLYPH = { clubs: "♣", diamonds: "♦", spades: "♠", hearts: "♥" };

// Sprite sheet coordinates from assets/cards.json:
// 13 cols (A, 2..10, J, Q, K) x 4 rows (spades, hearts, diamonds, clubs)
const SUIT_ROW = { S: 0, H: 1, D: 2, C: 3 };
const RANK_COL = {
  A: 0, "2": 1, "3": 2, "4": 3, "5": 4, "6": 5, "7": 6,
  "8": 7, "9": 8, "10": 9, J: 10, Q: 11, K: 12,
};

const CARD_BACKS = [
  { id: "card_back_blue.png", label: "Blue" },
  { id: "card_back_red.png", label: "Red" },
  { id: "card_back_grey.png", label: "Grey" },
  { id: "card_back_retro_01.png", label: "Retro 1" },
  { id: "card_back_retro_02.png", label: "Retro 2" },
  { id: "card_back_retro_03.png", label: "Retro 3" },
  { id: "card_back_retro_04.png", label: "Retro 4" },
  { id: "card_back_AI_01.png", label: "AI 01" },
  { id: "card_back_AI_02.png", label: "AI 02" },
];

const CARD_BACK_IDS = new Set(CARD_BACKS.map((b) => b.id));
const DEFAULT_CARD_BACK = "card_back_blue.png";
const MAX_U64 = 18446744073709551615n;

function loadCardBack() {
  try {
    const saved = localStorage.getItem("mdhearts.cardBack");
    if (saved && CARD_BACK_IDS.has(saved)) return saved;
  } catch {
    // Ignore storage errors in restricted environments (sandboxed iframes, private mode)
  }
  return DEFAULT_CARD_BACK;
}

function saveCardBack(id) {
  if (!CARD_BACK_IDS.has(id)) return;
  try {
    localStorage.setItem("mdhearts.cardBack", id);
  } catch {
    // Ignore storage write errors
  }
}

// ── Worker RPC ────────────────────────────────────────────────────────
const MAX_WORKER_RECOVERIES = 2;
let worker = null;
let nextMsgId = 1;
const pending = new Map();
let workerEngineReady = false;
let workerErrorCount = 0;
let workerRecovering = false;

function currentSeatDifficulties() {
  const map = {};
  for (const seat of SEATS) {
    map[seat] =
      ui.state?.seat_difficulties?.[seat] ||
      $(`seat-diff-${seat}`)?.value ||
      $("global-difficulty")?.value ||
      "normal";
  }
  return map;
}

async function syncEngineConfig(state, epoch, { seatDiffs, humanSeat, thinkLimitMs }) {
  let nextState = state;
  if (humanSeat !== undefined && nextState.human_seat !== humanSeat) {
    nextState = await rpc("set_human_seat", { seat: humanSeat });
    if (epoch !== ui.stateEpoch) return null;
  }
  if (
    typeof thinkLimitMs === "number" &&
    nextState.think_limit_ms !== thinkLimitMs
  ) {
    nextState = await rpc("set_think_limit_ms", { ms: thinkLimitMs });
    if (epoch !== ui.stateEpoch) return null;
  }
  if (seatDiffs) {
    for (const seat of SEATS) {
      const wanted = seatDiffs[seat];
      if (wanted && nextState.seat_difficulties?.[seat] !== wanted) {
        nextState = await rpc("set_seat_difficulty", { seat, difficulty: wanted });
        if (epoch !== ui.stateEpoch) return null;
      }
    }
  }
  return nextState;
}

function createWorker() {
  const w = new Worker(new URL("./worker.js", import.meta.url), { type: "module" });
  workerEngineReady = false;
  w.onmessage = (event) => {
    if (w !== worker) return;
    const { id, ok, result, error } = event.data;
    const entry = pending.get(id);
    if (!entry) return;
    pending.delete(id);
    if (ok) entry.resolve(result);
    else entry.reject(new Error(error));
  };
  w.onerror = (err) => {
    if (w !== worker) return;
    const msg = err.message || "failed to load WASM";
    const workerErr = new Error(`Worker error: ${msg}`);
    worker = null;
    workerEngineReady = false;
    try {
      w.terminate();
    } catch {
      // Ignore terminate errors on an already-terminated worker
    }
    for (const entry of pending.values()) {
      entry.reject(workerErr);
    }
    pending.clear();
    ui.busy = false;
    ui.loopToken++;
    setBanner(`Worker error: ${msg} — restarting engine…`);
    recoverWorker(msg);
  };
  worker = w;
  return w;
}

async function recoverWorker(errMsg) {
  if (workerRecovering) return;
  const epoch = ++ui.stateEpoch;
  ui.loopToken++;
  workerErrorCount++;
  if (workerErrorCount > MAX_WORKER_RECOVERIES) {
    ui.busy = false;
    setBanner(`Worker error: ${errMsg} — click New Match to retry.`);
    return;
  }
  workerRecovering = true;
  ui.busy = true;
  ui.selectedPass.clear();
  ui.hintCards.clear();
  ui.lastExplain = null;
  ui.displayTrick = null;
  ui.displayWinner = null;
  ui.summaryDismissedRound = -1;

  const prevSeatDiffs = currentSeatDifficulties();
  const prevHumanSeat = ui.state
    ? ui.state.human_seat
    : $("select-mode")?.value === "watch"
      ? null
      : "south";
  const prevThinkLimit = ui.state?.think_limit_ms;
  const prevSeed = ui.state?.seed || null;
  const diff = $("global-difficulty")?.value || "normal";

  try {
    createWorker();
    let nextState = await rpc("init", { seed: prevSeed, difficulty: diff });
    if (epoch !== ui.stateEpoch) return;
    workerEngineReady = true;
    workerErrorCount = 0;

    nextState = await syncEngineConfig(nextState, epoch, {
      seatDiffs: prevSeatDiffs,
      humanSeat: prevHumanSeat,
      thinkLimitMs: prevThinkLimit,
    });
    if (!nextState || epoch !== ui.stateEpoch) return;

    applyState(nextState);
    ui.busy = false;
    render();
    setBanner(`Engine restarted after worker error (${errMsg})`);
    pumpBots();
  } catch (e) {
    if (epoch === ui.stateEpoch) {
      ui.busy = false;
      render();
      setBanner(`Worker recovery failed: ${e.message}`);
    }
  } finally {
    workerRecovering = false;
  }
}

function rpc(cmd, args = {}) {
  if (!worker) createWorker();
  return new Promise((resolve, reject) => {
    const id = nextMsgId++;
    pending.set(id, { resolve, reject });
    worker.postMessage({ id, cmd, args });
  });
}

// ── UI State ──────────────────────────────────────────────────────────
const ui = {
  state: null,
  selectedPass: new Set(),
  hintCards: new Set(),
  revealHands: false,
  revealAutoFromWatch: false,
  cardBack: loadCardBack(),
  botDelayMs: 420,
  busy: false,
  watchPaused: false,
  displayTrick: null, // holds completed 4-card trick briefly so user sees it
  displayWinner: null,
  lastExplain: null,
  lastTurnKey: null,
  summaryDismissedRound: -1,
  loopToken: 0,
  stateEpoch: 0,
};

const $ = (id) => document.getElementById(id);

function applyState(nextState) {
  const prevHuman = ui.state ? ui.state.human_seat : undefined;
  const nextHuman = nextState ? nextState.human_seat : undefined;
  if (prevHuman !== nextHuman) {
    if (nextHuman === null) {
      ui.revealAutoFromWatch = !ui.revealHands;
      ui.revealHands = true;
    } else if (prevHuman === null && ui.revealAutoFromWatch) {
      ui.revealHands = false;
      ui.revealAutoFromWatch = false;
    }
  }
  ui.state = nextState;
}

function setBanner(text, thinking = false) {
  const el = $("status-banner");
  el.textContent = text;
  el.classList.toggle("thinking", thinking);
}

function formatCardText(code) {
  const suit = code.slice(-1);
  const rank = code.slice(0, -1);
  const sym = { C: "♣", D: "♦", S: "♠", H: "♥" }[suit] || suit;
  const cls = suit === "H" || suit === "D" ? "suit-red" : "suit-black";
  return `<span class="${cls}">${rank}${sym}</span>`;
}

function makeCardEl(code, faceUp = true) {
  const div = document.createElement("span");
  div.className = `card-el ${faceUp ? "face" : "back"}`;
  if (faceUp && code) {
    const suit = code.slice(-1);
    const rank = code.slice(0, -1);
    const col = RANK_COL[rank] ?? 0;
    const row = SUIT_ROW[suit] ?? 0;
    const xPct = (col / 12) * 100;
    const yPct = (row / 3) * 100;
    div.style.backgroundPosition = `${xPct}% ${yPct}%`;
    div.setAttribute("aria-label", code);
  } else {
    const safeBack = CARD_BACK_IDS.has(ui.cardBack) ? ui.cardBack : DEFAULT_CARD_BACK;
    div.style.backgroundImage = `url("./assets/${safeBack}")`;
    div.setAttribute("aria-label", "Face-down card");
  }
  return div;
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

// ── Rendering ─────────────────────────────────────────────────────────
function render() {
  const st = ui.state;
  if (!st) return;

  // Topbar pills
  $("pill-round").textContent =
    st.phase === "passing"
      ? `Round ${st.round_number} · Passing`
      : `Round ${st.round_number} · Trick ${st.trick_number}/13`;
  $("pill-pass").textContent = `Pass: ${st.passing_direction}`;
  const hp = $("pill-hearts");
  hp.textContent = st.hearts_broken ? "♥ Hearts Broken" : "Hearts Unbroken";
  hp.classList.toggle("hearts-broken", st.hearts_broken);
  $("pill-seed").textContent = `Seed ${st.seed}`;
  const seedInput = $("input-seed");
  if (seedInput && document.activeElement !== seedInput) {
    seedInput.value = String(st.seed);
  }

  // Sync per-seat difficulty dropdowns
  SEATS.forEach((seat, idx) => {
    const diff = st.seat_difficulties[seat];
    const sel = $(`seat-diff-${seat}`);
    if (sel) sel.value = diff;

    const isHuman = st.human_seat === seat;
    $(`diff-${seat}`).textContent = isHuman ? "human" : diff;
    $(`rd-${seat}`).textContent = String(st.penalties_this_round[idx]);
    $(`tot-${seat}`).textContent = String(st.standings[idx]);

    const badge = $(`badge-${seat}`);
    const isTurn =
      st.phase === "playing" && !ui.displayTrick && st.expected_to_play === seat;
    badge.classList.toggle("turn", isTurn);

    // Void & moon flags
    const flags = $(`flags-${seat}`);
    flags.innerHTML = "";
    for (const v of st.tracker.voids[seat]) {
      const chip = document.createElement("span");
      chip.className = "void-chip";
      chip.textContent = SUIT_GLYPH[v] || v;
      chip.title = `Known void in ${v}`;
      flags.appendChild(chip);
    }
    const ms = st.tracker.moon_states[seat];
    if (ms && ms !== "inactive") {
      const mchip = document.createElement("span");
      mchip.className = "moon-chip";
      mchip.textContent = ms === "committed" ? "🌙 Moon!" : "🌙?";
      mchip.title = `Moon state: ${ms}`;
      flags.appendChild(mchip);
    }
  });

  $("label-south").textContent = st.human_seat === "south" ? "South (You)" : "South (Bot)";
  $("select-mode").value = st.human_seat === "south" ? "south" : "watch";
  $("btn-reveal").classList.toggle("active", ui.revealHands);
  $("btn-reveal").setAttribute("aria-pressed", String(ui.revealHands));
  const thinkInput = $("think-limit");
  if (thinkInput && document.activeElement !== thinkInput) {
    thinkInput.value = String(st.think_limit_ms ?? 1500);
  }

  // Opponent hands (N, W, E)
  for (const seat of ["north", "west", "east"]) {
    const container = $(`hand-${seat}`);
    container.innerHTML = "";
    container.classList.toggle("revealed", ui.revealHands);
    const cards = st.hands[seat] || [];
    for (const c of cards) {
      container.appendChild(makeCardEl(c, ui.revealHands));
    }
  }

  // South hand
  renderSouthHand(st);

  // Trick arena
  const trickPlays = ui.displayTrick || st.current_trick;
  const playMap = new Map(trickPlays.map((p) => [p.seat, p.card]));
  for (const seat of SEATS) {
    const slot = $(`slot-${seat}`);
    slot.innerHTML = "";
    slot.classList.toggle("winner-glow", Boolean(ui.displayWinner && ui.displayWinner === seat));
    const card = playMap.get(seat);
    if (card) {
      slot.appendChild(makeCardEl(card, true));
    }
  }

  // Action bar
  renderActionBar(st);

  // Banner (only overwrite if not mid-thinking)
  if (!ui.busy) {
    if (st.phase === "passing") {
      if (st.human_seat === "south") {
        if (st.pass_submitted?.south) {
          setBanner(
            "Your pass is submitted — click Finish Passing to resolve opponent passes."
          );
        } else {
          setBanner(
            `Pass 3 cards ${st.passing_direction} (${ui.selectedPass.size}/3 selected)`
          );
        }
      } else {
        setBanner(`Passing phase (${st.passing_direction}) — 4 bots`);
      }
    } else if (st.phase === "playing") {
      if (ui.displayWinner) {
        setBanner(`${SEAT_LABEL[ui.displayWinner]} takes the trick`);
      } else if (st.expected_to_play === st.human_seat) {
        setBanner("Your turn — choose a highlighted card");
      } else {
        setBanner(`${SEAT_LABEL[st.expected_to_play]} to play…`);
      }
    } else if (st.phase === "round_over") {
      setBanner(`Round ${st.round_number} complete — review scores or deal next round`);
    } else if (st.phase === "match_over") {
      const w = st.match_winner ? SEAT_LABEL[st.match_winner] : "—";
      setBanner(`Match complete — ${w} wins!`);
    }
  }

  // Sync Move Evaluator seat dropdown with active turn and annotate non-turn seats
  const evalSeat = $("eval-seat");
  if (evalSeat) {
    for (const opt of evalSeat.options) {
      const seat = opt.value;
      const base = SEAT_LABEL[seat] || seat;
      if (st.phase === "playing") {
        opt.textContent =
          seat === st.expected_to_play ? `${base} (to play)` : `${base} (waiting)`;
      } else {
        opt.textContent = base;
      }
    }
    if (st.phase === "playing") {
      const turnKey = `${st.seed}:${st.round_number}:${st.trick_number}:${st.current_trick.length}:${st.expected_to_play}`;
      if (turnKey !== ui.lastTurnKey) {
        ui.lastTurnKey = turnKey;
        if (document.activeElement !== evalSeat) {
          evalSeat.value = st.expected_to_play;
        }
      }
    } else {
      ui.lastTurnKey = null;
    }
  }

  // Inspector panels
  renderExplain(ui.lastExplain || st.last_bot_explain);
  renderTracker(st);
  renderScoreboard(st);
  renderSummaryOverlay(st);
}

function renderSouthHand(st) {
  const container = $("hand-south");
  container.innerHTML = "";
  const cards = st.hands.south || [];
  const isHumanSouth = st.human_seat === "south";
  const legalSet = new Set(
    st.phase === "playing" && st.expected_to_play === "south" ? st.legal_moves : []
  );
  const receivedSet = new Set(st.pass_received || []);

  for (const code of cards) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "card-btn";
    btn.appendChild(makeCardEl(code, isHumanSouth || ui.revealHands));

    if (receivedSet.has(code)) btn.classList.add("received");
    if (ui.hintCards.has(code)) btn.classList.add("hinted");

    if (st.phase === "passing" && isHumanSouth && !st.pass_submitted?.south) {
      btn.classList.add("pass-pick");
      if (ui.selectedPass.has(code)) btn.classList.add("selected");
      btn.addEventListener("click", () => togglePassCard(code));
    } else if (st.phase === "playing" && isHumanSouth && !ui.displayTrick) {
      if (legalSet.has(code) && !ui.busy) {
        btn.classList.add("legal");
        btn.addEventListener("click", () => onHumanPlay(code));
      } else {
        btn.classList.add("disabled");
        btn.disabled = true;
      }
    } else {
      btn.disabled = true;
    }

    container.appendChild(btn);
  }
}

function renderActionBar(st) {
  const bar = $("action-bar");
  bar.innerHTML = "";

  if (st.phase === "passing") {
    const southSubmitted = st.human_seat === "south" && Boolean(st.pass_submitted?.south);
    if (st.human_seat === "south" && !southSubmitted) {
      const passBtn = document.createElement("button");
      passBtn.type = "button";
      passBtn.className = "btn primary";
      passBtn.textContent = `Pass 3 Cards ${st.passing_direction}`;
      passBtn.disabled = ui.selectedPass.size !== 3 || ui.busy;
      passBtn.addEventListener("click", onSubmitPass);
      bar.appendChild(passBtn);

      const hintBtn = document.createElement("button");
      hintBtn.type = "button";
      hintBtn.className = "btn gold";
      hintBtn.textContent = "AI Pass Hint";
      hintBtn.disabled = ui.busy;
      hintBtn.addEventListener("click", () => onPassHint("south"));
      bar.appendChild(hintBtn);
    } else if (st.human_seat === null) {
      const playPause = document.createElement("button");
      playPause.type = "button";
      playPause.className = "btn primary";
      playPause.textContent = ui.watchPaused ? "Resume Bots" : "Pause Bots";
      playPause.addEventListener("click", () => {
        ui.watchPaused = !ui.watchPaused;
        ui.loopToken++;
        render();
        if (!ui.watchPaused) pumpBots();
      });
      bar.appendChild(playPause);
    }

    const autoBtn = document.createElement("button");
    autoBtn.type = "button";
    autoBtn.className = southSubmitted ? "btn primary" : "btn";
    autoBtn.textContent = southSubmitted ? "Finish Passing" : "Auto Pass";
    autoBtn.disabled = ui.busy;
    autoBtn.addEventListener("click", () => onAutoPass(false));
    bar.appendChild(autoBtn);
  } else if (st.phase === "playing" && st.human_seat === null) {
    const playPause = document.createElement("button");
    playPause.type = "button";
    playPause.className = "btn primary";
    playPause.textContent = ui.watchPaused ? "Resume Bots" : "Pause Bots";
    playPause.addEventListener("click", () => {
      ui.watchPaused = !ui.watchPaused;
      ui.loopToken++;
      render();
      if (!ui.watchPaused) pumpBots();
    });
    bar.appendChild(playPause);

    const stepBtn = document.createElement("button");
    stepBtn.type = "button";
    stepBtn.className = "btn";
    stepBtn.textContent = "Step 1 Move";
    stepBtn.disabled = ui.busy;
    stepBtn.addEventListener("click", async () => {
      if (ui.busy) return;
      ui.watchPaused = true;
      ui.loopToken++;
      await stepSingleBot();
    });
    bar.appendChild(stepBtn);
  } else if (st.phase === "round_over") {
    const { endsMatch, isTiebreaker } = roundEndInfo(st);
    const nextBtn = document.createElement("button");
    nextBtn.type = "button";
    nextBtn.className = "btn primary";
    nextBtn.textContent = endsMatch
      ? "Finish Match"
      : isTiebreaker
        ? "Play Tiebreaker Round"
        : "Score & Deal Next Round";
    nextBtn.disabled = ui.busy;
    nextBtn.addEventListener("click", onFinishRound);
    bar.appendChild(nextBtn);
  } else if (st.phase === "match_over") {
    const newBtn = document.createElement("button");
    newBtn.type = "button";
    newBtn.className = "btn primary";
    newBtn.textContent = "Play Another Match";
    newBtn.addEventListener("click", () => startNewMatch(null));
    bar.appendChild(newBtn);
  }
}

function renderExplain(exp) {
  const meta = $("explain-meta");
  const wrap = $("explain-candidates");
  const statsBox = $("search-stats-box");
  const statsGrid = $("search-stats-grid");

  if (!exp) {
    meta.innerHTML = "";
    wrap.innerHTML =
      '<div class="parts-line">Play a trick or click Hint / Evaluate to see candidate scores and search breakdowns.</div>';
    statsBox.hidden = true;
    return;
  }

  meta.innerHTML = `
    <span class="stat-chip"><span>Seat</span>${SEAT_LABEL[exp.seat]}</span>
    <span class="stat-chip"><span>AI</span>${exp.difficulty}</span>
    <span class="stat-chip"><span>Style</span>${exp.style.replace("_", " ")}</span>
    <span class="stat-chip"><span>Time</span>${exp.elapsed_ms} ms</span>
    ${exp.chosen ? `<span class="stat-chip"><span>Pick</span>${formatCardText(exp.chosen)}</span>` : ""}
  `;

  if (!exp.candidates || exp.candidates.length === 0) {
    if (ui.state?.phase === "playing" && exp.seat !== ui.state.expected_to_play) {
      wrap.innerHTML = `<div class="parts-line">No legal candidates for ${SEAT_LABEL[exp.seat]} — it is ${SEAT_LABEL[ui.state.expected_to_play]}'s turn to play.</div>`;
    } else {
      wrap.innerHTML = '<div class="parts-line">No legal candidates for this seat right now.</div>';
    }
  } else {
    const hasParts = exp.candidates.some((c) => c.parts);
    const rows = exp.candidates
      .map((c) => {
        const chosenCls = c.card === exp.chosen ? "chosen-row" : "";
        const delta = c.total_score - c.base_score;
        const deltaStr = delta === 0 ? "0" : delta > 0 ? `+${delta}` : String(delta);
        let partsCell = "";
        if (hasParts && c.parts) {
          const p = c.parts;
          const items = [
            p.feed && `feed ${p.feed}`,
            p.self_capture && `self ${p.self_capture}`,
            p.next_start && `next ${p.next_start}`,
            p.next_probe && `probe ${p.next_probe}`,
            p.qs_risk && `Q♠ ${p.qs_risk}`,
            p.ctrl_hearts && `ctrl♥ ${p.ctrl_hearts}`,
            p.ctrl_handoff && `handoff ${p.ctrl_handoff}`,
            p.moon_relief && `moon ${p.moon_relief}`,
            p.capped_delta && `cap ${p.capped_delta}`,
          ].filter(Boolean);
          partsCell = `<td class="parts-line">${items.join(" · ") || "—"}</td>`;
        } else if (hasParts) {
          partsCell = "<td>—</td>";
        }
        return `<tr class="${chosenCls}">
          <td><strong>${formatCardText(c.card)}</strong></td>
          <td>${c.base_score}</td>
          ${hasParts ? `<td>${deltaStr}</td>` : ""}
          <td><strong>${c.total_score}</strong></td>
          ${partsCell}
        </tr>`;
      })
      .join("");

    wrap.innerHTML = `<table class="data-table">
      <thead><tr>
        <th>Card</th>
        <th>Base</th>
        ${hasParts ? "<th>Cont Δ</th>" : ""}
        <th>Total</th>
        ${hasParts ? "<th>Breakdown</th>" : ""}
      </tr></thead>
      <tbody>${rows}</tbody>
    </table>`;
  }

  if (exp.stats) {
    const s = exp.stats;
    statsBox.hidden = false;
    statsGrid.innerHTML = `
      <span class="stat-chip"><span>Scanned</span>${s.scanned}</span>
      <span class="stat-chip"><span>A/B/C</span>${s.scanned_phase_a}/${s.scanned_phase_b}/${s.scanned_phase_c}</span>
      <span class="stat-chip"><span>Tier</span>${s.tier}</span>
      <span class="stat-chip"><span>Leverage</span>${s.leverage_score}</span>
      <span class="stat-chip"><span>Util</span>${s.utilization}%</span>
      <span class="stat-chip"><span>D2 Samples</span>${s.depth2_samples}</span>
      <span class="stat-chip"><span>Endgame DP</span>${s.endgame_dp_hits}</span>
      <span class="stat-chip"><span>Next3 Hits</span>${s.next3_tiny_hits}</span>
      <span class="stat-chip"><span>Nudges</span>${s.planner_nudge_hits}</span>
    `;
  } else {
    statsBox.hidden = true;
  }
}

function renderTracker(st) {
  $("tracker-unseen").textContent = `${st.tracker.unseen_count} unseen`;
  const rows = SEATS.map((seat) => {
    const voids = st.tracker.voids[seat].map((v) => SUIT_GLYPH[v] || v).join(" ") || "—";
    const b = st.tracker.beliefs[seat];
    const qs = `${Math.round((b.qs_risk || 0) * 100)}%`;
    const ml = `${Math.round((b.moon_likelihood || 0) * 100)}%`;
    const ent = (b.entropy || 0).toFixed(2);
    return `<tr>
      <td><strong>${SEAT_LABEL[seat]}</strong></td>
      <td>${voids}</td>
      <td>${st.tracker.moon_states[seat]}</td>
      <td>${qs}</td>
      <td>${ml}</td>
      <td>${ent}</td>
    </tr>`;
  }).join("");

  $("tracker-table").innerHTML = `<table class="data-table">
    <thead><tr><th>Seat</th><th>Voids</th><th>Moon</th><th>Q♠ Risk</th><th>Moon %</th><th>Ent</th></tr></thead>
    <tbody>${rows}</tbody>
  </table>`;

  const ltBox = $("last-trick-box");
  if (!st.last_trick) {
    ltBox.textContent = "No completed tricks yet this round.";
  } else {
    const plays = st.last_trick.plays
      .map((p) => `${SEAT_LABEL[p.seat][0]}:${formatCardText(p.card)}`)
      .join(" · ");
    ltBox.innerHTML = `Winner: <strong>${SEAT_LABEL[st.last_trick.winner]}</strong> (+${st.last_trick.penalties} pts)<br>${plays}`;
  }
}

function appliedRoundDeltas(penalties) {
  const moonIdx = penalties.findIndex((p) => p === 26);
  if (moonIdx >= 0) {
    return penalties.map((_, i) => (i === moonIdx ? 0 : 26));
  }
  return penalties.slice();
}

function roundEndInfo(st) {
  const roundDeltas = appliedRoundDeltas(st.penalties_this_round);
  const totals = st.standings.map((s, i) => s + roundDeltas[i]);
  const anyOver100 = totals.some((t) => t >= 100);
  const minScore = Math.min(...totals);
  const uniqueMin = totals.filter((t) => t === minScore).length === 1;
  return {
    roundDeltas,
    totals,
    endsMatch: anyOver100 && uniqueMin,
    isTiebreaker: anyOver100 && !uniqueMin,
  };
}

function renderScoreboard(st) {
  const hist = st.round_history || [];
  const rows = hist
    .map((r) => {
      const m = r.moon_shooter ? ` 🌙 ${SEAT_LABEL[r.moon_shooter][0]}` : "";
      return `<tr>
        <td>R${r.round_number}${m}</td>
        <td>+${r.deltas[0]} (${r.totals[0]})</td>
        <td>+${r.deltas[1]} (${r.totals[1]})</td>
        <td>+${r.deltas[2]} (${r.totals[2]})</td>
        <td>+${r.deltas[3]} (${r.totals[3]})</td>
      </tr>`;
    })
    .join("");

  let currentRow = "";
  if (st.phase === "match_over") {
    const tot = st.standings;
    currentRow = `<tr class="chosen-row">
      <td><strong>Final</strong></td>
      <td><strong>${tot[0]}</strong></td>
      <td><strong>${tot[1]}</strong></td>
      <td><strong>${tot[2]}</strong></td>
      <td><strong>${tot[3]}</strong></td>
    </tr>`;
  } else {
    const deltas =
      st.phase === "round_over"
        ? appliedRoundDeltas(st.penalties_this_round)
        : st.penalties_this_round;
    const tot = st.standings.map((s, i) =>
      st.phase === "round_over" ? s + deltas[i] : s
    );
    currentRow = `<tr class="chosen-row">
      <td><strong>Now</strong></td>
      <td>+${deltas[0]} (<strong>${tot[0]}</strong>)</td>
      <td>+${deltas[1]} (<strong>${tot[1]}</strong>)</td>
      <td>+${deltas[2]} (<strong>${tot[2]}</strong>)</td>
      <td>+${deltas[3]} (<strong>${tot[3]}</strong>)</td>
    </tr>`;
  }

  $("scoreboard-table").innerHTML = `<table class="data-table">
    <thead><tr><th>Round</th><th>North</th><th>East</th><th>South</th><th>West</th></tr></thead>
    <tbody>
      ${rows}
      ${currentRow}
    </tbody>
  </table>`;
}

function renderSummaryOverlay(st) {
  const overlay = $("summary-overlay");
  if (
    (st.phase !== "round_over" && st.phase !== "match_over") ||
    ui.displayTrick ||
    ui.summaryDismissedRound === st.round_number
  ) {
    overlay.hidden = true;
    return;
  }

  const wasHidden = overlay.hidden;
  overlay.hidden = false;
  const title = $("summary-title");
  const body = $("summary-body");
  const nextBtn = $("btn-summary-next");
  nextBtn.disabled = ui.busy;

  let roundDeltas;
  let totals;
  let tieNote = "";
  if (st.phase === "match_over") {
    const last = (st.round_history || []).at(-1);
    roundDeltas = last ? last.deltas : appliedRoundDeltas(st.penalties_this_round);
    totals = st.standings;
    title.textContent = `Match Over — ${SEAT_LABEL[st.match_winner] || ""} Wins!`;
    nextBtn.textContent = "New Match";
  } else {
    const moonIdx = st.penalties_this_round.findIndex((p) => p === 26);
    const info = roundEndInfo(st);
    roundDeltas = info.roundDeltas;
    totals = info.totals;
    title.textContent =
      moonIdx >= 0
        ? `Round ${st.round_number} — 🌙 ${SEAT_LABEL[SEATS[moonIdx]]} Shot the Moon!`
        : `Round ${st.round_number} Complete`;
    nextBtn.textContent = info.endsMatch
      ? "Finish Match"
      : info.isTiebreaker
        ? "Play Tiebreaker Round"
        : "Next Round";
    if (info.isTiebreaker) {
      tieNote =
        '<p class="parts-line">Lowest score is tied at 100+ — play a tiebreaker round to determine the winner.</p>';
    }
  }

  const rows = SEATS.map(
    (s, i) =>
      `<tr><td><strong>${SEAT_LABEL[s]}</strong></td><td>+${roundDeltas[i]}</td><td><strong>${totals[i]}</strong></td></tr>`
  ).join("");
  body.innerHTML = `<table class="data-table">
    <thead><tr><th>Seat</th><th>Round</th><th>Total</th></tr></thead>
    <tbody>${rows}</tbody>
  </table>${tieNote}`;

  if (wasHidden) {
    nextBtn.focus();
  }
}

// ── Game Actions ──────────────────────────────────────────────────────
function togglePassCard(code) {
  if (ui.busy) return;
  if (ui.selectedPass.has(code)) {
    ui.selectedPass.delete(code);
  } else if (ui.selectedPass.size < 3) {
    ui.selectedPass.add(code);
  }
  render();
}

async function onPassHint(seat = "south") {
  if (ui.busy || !ui.state || ui.state.phase !== "passing") return;
  if (ui.state.pass_submitted?.[seat]) {
    setBanner(`${SEAT_LABEL[seat]} has already submitted a pass.`);
    return;
  }
  const epoch = ui.stateEpoch;
  ui.busy = true;
  render();
  setBanner(`Computing pass hint for ${SEAT_LABEL[seat]}…`, true);
  let errMsg = null;
  let hintMsg = null;
  try {
    const cards = await rpc("suggest_pass", { seat });
    if (epoch !== ui.stateEpoch) return;
    if (ui.state.human_seat === "south" && seat === "south") {
      ui.selectedPass = new Set(cards);
      ui.hintCards = new Set(cards);
    } else {
      ui.hintCards = seat === "south" ? new Set(cards) : new Set();
      hintMsg = `${SEAT_LABEL[seat]} pass hint: ${cards.join(", ")}`;
    }
  } catch (e) {
    if (epoch === ui.stateEpoch) errMsg = `Pass hint error: ${e.message}`;
  } finally {
    if (epoch === ui.stateEpoch) {
      ui.busy = false;
      render();
      if (errMsg) setBanner(errMsg);
      else if (hintMsg) setBanner(hintMsg);
      pumpBots();
    }
  }
}

async function onSubmitPass() {
  if (ui.busy || ui.selectedPass.size !== 3) return;
  const epoch = ui.stateEpoch;
  ui.busy = true;
  ui.hintCards.clear();
  render();
  setBanner("Submitting passes…", true);
  try {
    const nextState = await rpc("submit_pass", { cards: Array.from(ui.selectedPass) });
    if (epoch !== ui.stateEpoch) return;
    applyState(nextState);
    ui.selectedPass.clear();
  } catch (e) {
    if (epoch === ui.stateEpoch) {
      ui.busy = false;
      render();
      setBanner(`Pass error: ${e.message}`);
      pumpBots();
    }
    return;
  } finally {
    if (epoch === ui.stateEpoch) ui.busy = false;
  }
  if (epoch !== ui.stateEpoch) return;
  render();
  pumpBots();
}

async function onAutoPass(fromPump = false) {
  if (ui.busy) return false;
  const epoch = ui.stateEpoch;
  ui.busy = true;
  ui.hintCards.clear();
  render();
  setBanner("Bots choosing passes…", true);
  try {
    const nextState = await rpc("auto_pass_all");
    if (epoch !== ui.stateEpoch) return false;
    applyState(nextState);
    ui.selectedPass.clear();
  } catch (e) {
    if (epoch === ui.stateEpoch) {
      ui.busy = false;
      render();
      setBanner(`Auto-pass error: ${e.message}`);
    }
    return false;
  } finally {
    if (epoch === ui.stateEpoch) ui.busy = false;
  }
  if (epoch !== ui.stateEpoch) return false;
  render();
  if (!fromPump) pumpBots();
  return true;
}

async function onHumanPlay(code) {
  if (ui.busy) return;
  const epoch = ui.stateEpoch;
  ui.busy = true;
  ui.hintCards.clear();
  try {
    const res = await rpc("play_card", { card: code });
    if (epoch !== ui.stateEpoch) return;
    applyState(res.state);
    if (res.trick_completed && res.state.last_trick) {
      await showCompletedTrick(res.state.last_trick, epoch);
      if (epoch !== ui.stateEpoch) return;
    }
  } catch (e) {
    if (epoch === ui.stateEpoch) {
      ui.busy = false;
      render();
      setBanner(`Play error: ${e.message}`);
      pumpBots();
    }
    return;
  } finally {
    if (epoch === ui.stateEpoch) ui.busy = false;
  }
  if (epoch !== ui.stateEpoch) return;
  render();
  pumpBots();
}

async function showCompletedTrick(lastTrick, epoch) {
  if (epoch !== ui.stateEpoch) return;
  ui.displayTrick = lastTrick.plays;
  ui.displayWinner = lastTrick.winner;
  render();
  await sleep(Math.max(450, ui.botDelayMs + 250));
  if (epoch !== ui.stateEpoch) return;
  ui.displayTrick = null;
  ui.displayWinner = null;
}

async function stepSingleBot() {
  if (ui.busy || !ui.state || ui.state.phase !== "playing") return false;
  const epoch = ui.stateEpoch;
  const seat = ui.state.expected_to_play;
  ui.busy = true;
  render();
  setBanner(`${SEAT_LABEL[seat]} (${ui.state.seat_difficulties[seat]}) thinking…`, true);
  let errMsg = null;
  try {
    const res = await rpc("step_bot");
    if (epoch !== ui.stateEpoch) return false;
    applyState(res.state);
    if (res.explain) ui.lastExplain = res.explain;
    if (res.trick_completed && res.state.last_trick) {
      await showCompletedTrick(res.state.last_trick, epoch);
      if (epoch !== ui.stateEpoch) return false;
    }
    return true;
  } catch (e) {
    if (epoch === ui.stateEpoch) errMsg = `Bot error: ${e.message}`;
    return false;
  } finally {
    if (epoch === ui.stateEpoch) {
      ui.busy = false;
      render();
      if (errMsg) setBanner(errMsg);
    }
  }
}

async function pumpBots() {
  const token = ++ui.loopToken;
  const epoch = ui.stateEpoch;
  while (token === ui.loopToken && epoch === ui.stateEpoch && ui.state) {
    if (ui.busy) {
      await sleep(40);
      continue;
    }
    const st = ui.state;
    if (st.phase === "passing") {
      if (st.human_seat === null && !ui.watchPaused) {
        await sleep(ui.botDelayMs);
        if (
          token !== ui.loopToken ||
          epoch !== ui.stateEpoch ||
          ui.watchPaused ||
          ui.state?.human_seat !== null
        ) {
          return;
        }
        if (ui.busy) continue;
        const ok = await onAutoPass(true);
        if (!ok || token !== ui.loopToken || epoch !== ui.stateEpoch) return;
        continue;
      }
      return;
    }
    if (st.phase !== "playing") return;
    if (st.human_seat !== null && st.expected_to_play === st.human_seat) return;
    if (st.human_seat === null && ui.watchPaused) return;

    await sleep(ui.botDelayMs);
    if (
      token !== ui.loopToken ||
      epoch !== ui.stateEpoch ||
      (ui.state?.human_seat === null && ui.watchPaused)
    ) {
      return;
    }
    if (ui.busy) continue;
    const ok = await stepSingleBot();
    if (!ok || token !== ui.loopToken || epoch !== ui.stateEpoch) return;
  }
}

async function onFinishRound() {
  if (ui.busy) return;
  if (ui.state && ui.state.phase === "match_over") {
    await startNewMatch(null);
    return;
  }
  const epoch = ++ui.stateEpoch;
  ui.loopToken++;
  ui.busy = true;
  ui.summaryDismissedRound = -1;
  ui.selectedPass.clear();
  ui.hintCards.clear();
  ui.lastExplain = null;
  ui.displayTrick = null;
  ui.displayWinner = null;
  try {
    const nextState = await rpc("finish_round");
    if (epoch !== ui.stateEpoch) return;
    applyState(nextState);
  } catch (e) {
    if (epoch === ui.stateEpoch) {
      ui.busy = false;
      render();
      setBanner(`Finish round error: ${e.message}`);
      pumpBots();
    }
    return;
  } finally {
    if (epoch === ui.stateEpoch) ui.busy = false;
  }
  if (epoch !== ui.stateEpoch) return;
  render();
  pumpBots();
}

async function startNewMatch(seed) {
  const epoch = ++ui.stateEpoch;
  ui.loopToken++;
  ui.busy = true;
  ui.summaryDismissedRound = -1;
  ui.selectedPass.clear();
  ui.hintCards.clear();
  ui.lastExplain = null;
  ui.lastTurnKey = null;
  ui.displayTrick = null;
  ui.displayWinner = null;
  workerErrorCount = 0;

  const seatDiffs = currentSeatDifficulties();
  const prevHumanSeat = ui.state
    ? ui.state.human_seat
    : $("select-mode")?.value === "watch"
      ? null
      : "south";
  const prevThinkLimit = ui.state?.think_limit_ms;
  const diff = $("global-difficulty").value;
  const cmd = workerEngineReady ? "new_match" : "init";
  try {
    let nextState = await rpc(cmd, { seed, difficulty: diff });
    if (epoch !== ui.stateEpoch) return;
    workerEngineReady = true;
    nextState = await syncEngineConfig(nextState, epoch, {
      seatDiffs,
      humanSeat: cmd === "init" ? prevHumanSeat : undefined,
      thinkLimitMs: cmd === "init" ? prevThinkLimit : undefined,
    });
    if (!nextState || epoch !== ui.stateEpoch) return;
    applyState(nextState);
  } catch (e) {
    if (epoch === ui.stateEpoch) {
      ui.busy = false;
      render();
      setBanner(`New match error: ${e.message}`);
      pumpBots();
    }
    return;
  } finally {
    if (epoch === ui.stateEpoch) ui.busy = false;
  }
  if (epoch !== ui.stateEpoch) return;
  render();
  pumpBots();
}

async function runEvaluate(seat, diffOverride) {
  if (ui.busy || !ui.state) return;
  if (ui.state.phase === "passing") {
    await onPassHint(seat);
    return;
  }
  if (ui.state.phase !== "playing") return;
  const epoch = ui.stateEpoch;
  ui.busy = true;
  let errMsg = null;
  setBanner(`Evaluating ${SEAT_LABEL[seat]}…`, true);
  try {
    const exp = await rpc("explain_seat", { seat, difficulty: diffOverride || null });
    if (epoch !== ui.stateEpoch) return;
    ui.lastExplain = exp;
    ui.hintCards = exp.chosen ? new Set([exp.chosen]) : new Set();
    switchTab("ai");
  } catch (e) {
    if (epoch === ui.stateEpoch) errMsg = `Explain error: ${e.message}`;
  } finally {
    if (epoch === ui.stateEpoch) {
      ui.busy = false;
      render();
      if (errMsg) setBanner(errMsg);
      pumpBots();
    }
  }
}

function switchTab(name) {
  document.querySelectorAll(".tab-btn").forEach((btn) => {
    const active = btn.dataset.tab === name;
    btn.classList.toggle("active", active);
    btn.setAttribute("aria-selected", String(active));
  });
  document.querySelectorAll(".tab-pane").forEach((pane) => {
    pane.classList.toggle("active", pane.id === `tab-${name}`);
  });
}

function buildBackPicker() {
  const picker = $("back-picker");
  picker.innerHTML = "";
  for (const item of CARD_BACKS) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "back-thumb" + (ui.cardBack === item.id ? " active" : "");
    btn.innerHTML = `<img src="./assets/${item.id}" alt="${item.label}" /><span>${item.label}</span>`;
    btn.addEventListener("click", () => {
      ui.cardBack = item.id;
      saveCardBack(item.id);
      buildBackPicker();
      render();
    });
    picker.appendChild(btn);
  }
}

// ── Event Wiring ──────────────────────────────────────────────────────
function wireEvents() {
  $("global-difficulty").addEventListener("change", async (e) => {
    const epoch = ui.stateEpoch;
    try {
      const nextState = await rpc("set_difficulty", { difficulty: e.target.value });
      if (epoch !== ui.stateEpoch) return;
      applyState(nextState);
      render();
    } catch (err) {
      if (epoch === ui.stateEpoch) setBanner(`Difficulty update error: ${err.message}`);
    }
  });

  $("btn-new-match").addEventListener("click", () => startNewMatch(null));

  $("btn-hint").addEventListener("click", () => {
    const st = ui.state;
    if (!st) return;
    let seat;
    if (st.phase === "playing") {
      seat = st.expected_to_play || st.human_seat || "south";
    } else if (st.phase === "passing") {
      seat = st.human_seat || $("eval-seat").value || "south";
    } else {
      return;
    }
    const diff = $("eval-diff").value || null;
    $("eval-seat").value = seat;
    runEvaluate(seat, diff);
  });

  $("btn-eval-now").addEventListener("click", () => {
    runEvaluate($("eval-seat").value, $("eval-diff").value || null);
  });

  $("btn-reveal").addEventListener("click", () => {
    ui.revealHands = !ui.revealHands;
    ui.revealAutoFromWatch = false;
    render();
  });

  $("btn-toggle-inspector").addEventListener("click", () => {
    const ws = $("workspace");
    const collapsed = ws.classList.toggle("inspector-collapsed");
    $("btn-toggle-inspector").classList.toggle("active", !collapsed);
    $("btn-toggle-inspector").setAttribute("aria-pressed", String(!collapsed));
  });

  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      const overlay = $("summary-overlay");
      if (overlay && !overlay.hidden && ui.state) {
        ui.summaryDismissedRound = ui.state.round_number;
        render();
      }
    }
  });

  document.querySelectorAll(".tab-btn").forEach((btn) => {
    btn.addEventListener("click", () => switchTab(btn.dataset.tab));
  });

  $("btn-summary-next").addEventListener("click", onFinishRound);
  $("btn-summary-inspect").addEventListener("click", () => {
    if (ui.state) ui.summaryDismissedRound = ui.state.round_number;
    render();
  });

  // Lab controls
  $("btn-deal-seed").addEventListener("click", () => {
    const raw = $("input-seed").value.trim();
    if (!/^\d+$/.test(raw)) {
      setBanner("Seed must be a non-negative integer");
      return;
    }
    if (BigInt(raw) > MAX_U64) {
      setBanner("Seed must be at most 18446744073709551615 (u64 max)");
      return;
    }
    startNewMatch(raw);
  });

  $("btn-random-seed").addEventListener("click", () => startNewMatch(null));

  $("btn-restart-round").addEventListener("click", async () => {
    const epoch = ++ui.stateEpoch;
    ui.loopToken++;
    ui.busy = true;
    ui.selectedPass.clear();
    ui.hintCards.clear();
    ui.lastExplain = null;
    ui.displayTrick = null;
    ui.displayWinner = null;
    ui.summaryDismissedRound = -1;
    try {
      const nextState = await rpc("restart_round");
      if (epoch !== ui.stateEpoch) return;
      applyState(nextState);
    } catch (e) {
      if (epoch === ui.stateEpoch) {
        ui.busy = false;
        render();
        setBanner(`Restart round error: ${e.message}`);
        pumpBots();
      }
      return;
    } finally {
      if (epoch === ui.stateEpoch) ui.busy = false;
    }
    if (epoch !== ui.stateEpoch) return;
    render();
    pumpBots();
  });

  $("select-mode").addEventListener("change", async (e) => {
    const epoch = ++ui.stateEpoch;
    ui.loopToken++;
    ui.busy = true;
    ui.watchPaused = false;
    ui.displayTrick = null;
    ui.displayWinner = null;
    ui.summaryDismissedRound = -1;
    const seat = e.target.value === "watch" ? null : "south";
    try {
      const nextState = await rpc("set_human_seat", { seat });
      if (epoch !== ui.stateEpoch) return;
      applyState(nextState);
    } catch (err) {
      if (epoch === ui.stateEpoch) {
        ui.busy = false;
        render();
        setBanner(`Mode switch error: ${err.message}`);
        pumpBots();
      }
      return;
    } finally {
      if (epoch === ui.stateEpoch) ui.busy = false;
    }
    if (epoch !== ui.stateEpoch) return;
    render();
    pumpBots();
  });

  $("think-limit").addEventListener("change", async (e) => {
    const epoch = ui.stateEpoch;
    const parsed = Number.parseInt(e.target.value, 10);
    const ms = Math.min(60000, Math.max(0, Number.isNaN(parsed) ? 0 : parsed));
    e.target.value = String(ms);
    try {
      const nextState = await rpc("set_think_limit_ms", { ms });
      if (epoch !== ui.stateEpoch) return;
      applyState(nextState);
      render();
    } catch (err) {
      if (epoch === ui.stateEpoch) setBanner(`Think limit error: ${err.message}`);
    }
  });

  $("bot-delay").addEventListener("input", (e) => {
    ui.botDelayMs = Number.parseInt(e.target.value, 10) || 420;
    $("bot-delay-label").textContent = `${ui.botDelayMs} ms`;
  });

  document.querySelectorAll(".seat-diff-select").forEach((sel) => {
    sel.addEventListener("change", async (e) => {
      const epoch = ui.stateEpoch;
      try {
        const nextState = await rpc("set_seat_difficulty", {
          seat: e.target.dataset.seat,
          difficulty: e.target.value,
        });
        if (epoch !== ui.stateEpoch) return;
        applyState(nextState);
        render();
      } catch (err) {
        if (epoch === ui.stateEpoch) setBanner(`Seat difficulty error: ${err.message}`);
      }
    });
  });

  $("btn-export-snap").addEventListener("click", async () => {
    try {
      $("snapshot-json").value = await rpc("export_snapshot");
    } catch (e) {
      setBanner(`Export failed: ${e.message}`);
    }
  });

  $("btn-copy-snap").addEventListener("click", async () => {
    const box = $("snapshot-json");
    try {
      if (!box.value.trim()) box.value = await rpc("export_snapshot");
    } catch (e) {
      setBanner(`Export failed: ${e.message}`);
      return;
    }
    try {
      await navigator.clipboard.writeText(box.value);
      setBanner("Snapshot JSON copied to clipboard");
    } catch {
      box.select();
    }
  });

  $("btn-import-snap").addEventListener("click", async () => {
    const raw = $("snapshot-json").value.trim();
    if (!raw) return;
    const epoch = ++ui.stateEpoch;
    ui.displayTrick = null;
    ui.displayWinner = null;
    ui.loopToken++;
    ui.busy = true;
    try {
      const nextState = await rpc("import_snapshot", { json: raw });
      if (epoch !== ui.stateEpoch) return;
      applyState(nextState);
      ui.selectedPass.clear();
      ui.hintCards.clear();
      ui.lastExplain = null;
      ui.displayTrick = null;
      ui.displayWinner = null;
      ui.summaryDismissedRound = -1;
    } catch (e) {
      if (epoch === ui.stateEpoch) {
        try {
          const synced = await rpc("state");
          if (epoch === ui.stateEpoch) applyState(synced);
        } catch {
          // Keep existing ui.state if resync fails
        }
        if (epoch === ui.stateEpoch) {
          ui.busy = false;
          render();
          setBanner(`Import failed: ${e.message}`);
          pumpBots();
        }
      }
      return;
    } finally {
      if (epoch === ui.stateEpoch) ui.busy = false;
    }
    if (epoch !== ui.stateEpoch) return;
    render();
    pumpBots();
  });
}

// ── Boot ──────────────────────────────────────────────────────────────
async function boot() {
  buildBackPicker();
  wireEvents();
  const delayInput = $("bot-delay");
  if (delayInput) {
    const parsedDelay = Number.parseInt(delayInput.value, 10);
    ui.botDelayMs = Number.isNaN(parsedDelay) ? 420 : parsedDelay;
    delayInput.value = String(ui.botDelayMs);
    $("bot-delay-label").textContent = `${ui.botDelayMs} ms`;
  }
  const diffSelect = $("global-difficulty");
  const initialDiff = diffSelect?.value || "normal";
  const epoch = ui.stateEpoch;
  try {
    createWorker();
    const initState = await rpc("init", { difficulty: initialDiff });
    workerEngineReady = true;
    workerErrorCount = 0;
    const weightsPromise = rpc("weights_info")
      .then((weights) => {
        $("weights-pre").textContent = `Normal:\n${weights.normal}\n\nHard:\n${weights.hard}`;
      })
      .catch(() => {
        $("weights-pre").textContent = "Unavailable";
      });
    if (epoch !== ui.stateEpoch) {
      await weightsPromise;
      return;
    }
    applyState(initState);
    if (diffSelect && initState.seat_difficulties?.north) {
      diffSelect.value = initState.seat_difficulties.north;
    }
    render();
    pumpBots();
    await weightsPromise;
  } catch (e) {
    if (epoch === ui.stateEpoch) {
      setBanner(`Failed to initialize WASM engine: ${e.message}`);
    }
  }
}

boot();
