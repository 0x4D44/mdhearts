//! `explain`, `replay` and `play`: inspecting decisions and games.

use hearts_ai::arena::{bot_seed, play_game};
use hearts_ai::{AiConfig, Bot, make_bot_with};
use hearts_core::{Action, CardSet, Game, GameRecord, PlayerView, Rules, Seat};

#[derive(Debug, clap::Args)]
pub struct ExplainArgs {
    /// Bot whose decision to show (level name, config path or inline JSON).
    #[arg(long, default_value = "hard")]
    pub bot: String,
    /// Game seed (ignored with --record).
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    /// Number of actions to play (with Normal bots, or from --record) before deciding.
    #[arg(long, default_value_t = 12)]
    pub after: usize,
    /// Take the position from a saved game record (JSON).
    #[arg(long)]
    pub record: Option<String>,
    /// Bot seed.
    #[arg(long, default_value_t = 0)]
    pub bot_seed: u64,
}

#[derive(Debug, clap::Args)]
pub struct ReplayArgs {
    /// Game record (JSON) to print.
    pub file: String,
    /// Also print every trick.
    #[arg(long)]
    pub tricks: bool,
}

#[derive(Debug, clap::Args)]
pub struct PlayArgs {
    /// Comma-separated level names for North, East, South, West.
    #[arg(long, default_value = "hard,normal,normal,normal")]
    pub bots: String,
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    /// Save the game record here.
    #[arg(long)]
    pub out: Option<String>,
}

fn load_record(path: &str) -> Result<GameRecord, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    GameRecord::from_json(&text).map_err(|e| e.to_string())
}

fn cards(set: CardSet) -> String {
    set.iter()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn explain(args: &ExplainArgs) -> Result<(), String> {
    let cfg = crate::spec::parse_spec(&args.bot)?;
    let game = match &args.record {
        Some(path) => {
            let mut rec = load_record(path)?;
            rec.actions.truncate(args.after);
            Game::from_record(&rec).map_err(|e| e.to_string())?
        }
        None => {
            let mut g = Game::new(Rules::default(), args.seed);
            let normal = AiConfig::Heuristic(hearts_ai::HeuristicConfig::default());
            let mut bots: Vec<Box<dyn Bot>> = (0..4)
                .map(|s| make_bot_with(&normal, bot_seed(args.seed, s)))
                .collect();
            for _ in 0..args.after {
                let Some(&seat) = g.awaiting().first() else {
                    break;
                };
                let v = g.view(seat);
                let a = next_action(&mut *bots[seat.index()], &v);
                g.apply(a).map_err(|e| e.to_string())?;
            }
            g
        }
    };
    let Some(&seat) = game.awaiting().first() else {
        return Err("the game is over at that point".into());
    };
    let view = game.view(seat);
    print_view(&view);
    let mut bot = make_bot_with(&cfg, args.bot_seed);
    if view.is_my_turn() {
        let d = bot.decide_play(&view);
        println!(
            "\n{} plays {}{}",
            bot.name(),
            d.card,
            d.reason.map(|r| format!("  ({r})")).unwrap_or_default()
        );
        for (c, v) in &d.ranked {
            println!("  {c:>3}  {v:+8.3}");
        }
    } else {
        let p = bot.choose_pass(&view);
        println!(
            "\n{} passes {} {} {} {}",
            bot.name(),
            p[0],
            p[1],
            p[2],
            view.direction()
        );
    }
    Ok(())
}

fn next_action(bot: &mut dyn Bot, v: &PlayerView) -> Action {
    if v.is_my_turn() {
        Action::Play {
            seat: v.seat(),
            card: bot.choose_play(v),
        }
    } else {
        Action::Pass {
            seat: v.seat(),
            cards: bot.choose_pass(v),
        }
    }
}

fn print_view(v: &PlayerView) {
    println!(
        "{} to {}  round {}  pass {}  scores {:?}",
        v.seat(),
        if v.is_my_turn() { "play" } else { "pass" },
        v.round_index() + 1,
        v.direction(),
        v.scores()
    );
    println!("hand:  {}", cards(v.hand()));
    if let Some(p) = v.passed() {
        println!(
            "passed {} {} {} to {}",
            p[0],
            p[1],
            p[2],
            v.passed_to().map(|s| s.to_string()).unwrap_or_default()
        );
    }
    if let Some(r) = v.received() {
        println!("received {} {} {}", r[0], r[1], r[2]);
    }
    for (i, t) in v.completed_tricks().iter().enumerate() {
        let plays: Vec<String> = t
            .plays()
            .map(|(s, c)| format!("{}:{c}", &s.name()[..1]))
            .collect();
        println!(
            "trick {:>2}: {}  -> {}",
            i + 1,
            plays.join(" "),
            t.winner().map(|s| s.to_string()).unwrap_or_default()
        );
    }
    let cur: Vec<String> = v
        .current_trick()
        .plays()
        .map(|(s, c)| format!("{}:{c}", &s.name()[..1]))
        .collect();
    println!(
        "current: {}",
        if cur.is_empty() {
            "(leading)".to_string()
        } else {
            cur.join(" ")
        }
    );
    println!(
        "points taken this round {:?}  hearts broken {}",
        v.points_taken(),
        v.hearts_broken()
    );
    for s in Seat::ALL {
        if s != v.seat() {
            let voids: String = hearts_core::Suit::ALL
                .iter()
                .filter(|x| v.known_voids(s)[x.index()])
                .map(|x| x.letter())
                .collect();
            if !voids.is_empty() {
                println!("{s} is void in {voids}");
            }
        }
    }
}

pub fn replay(args: &ReplayArgs) -> Result<(), String> {
    let rec = load_record(&args.file)?;
    let game = Game::from_record(&rec).map_err(|e| e.to_string())?;
    println!(
        "seed {}  {} actions  rules {:?}",
        rec.seed,
        rec.actions.len(),
        rec.rules
    );
    for r in game.results() {
        let moon = r
            .score
            .moon
            .map(|s| format!("  MOON by {s}"))
            .unwrap_or_default();
        println!(
            "round {:>2} ({:>6}): points {:?}  totals {:?}{moon}",
            r.round_index + 1,
            r.direction.to_string(),
            r.score.awarded,
            r.totals
        );
        if args.tricks {
            for (i, t) in r.tricks.iter().enumerate() {
                let plays: Vec<String> = t
                    .plays()
                    .map(|(s, c)| format!("{}:{c}", &s.name()[..1]))
                    .collect();
                println!(
                    "    {:>2}: {}  -> {} ({} pts)",
                    i + 1,
                    plays.join(" "),
                    t.winner().map(|s| s.to_string()).unwrap_or_default(),
                    t.penalty()
                );
            }
        }
    }
    match game.outcome() {
        Some(o) => println!("final {:?}  winners {:?}", o.scores, o.winners),
        None => println!("game in progress, scores {:?}", game.scores()),
    }
    Ok(())
}

pub fn play(args: &PlayArgs) -> Result<(), String> {
    let specs: Vec<&str> = args.bots.split(';').collect();
    let specs: Vec<&str> = if specs.len() == 4 {
        specs
    } else {
        args.bots.split(',').collect()
    };
    if specs.len() != 4 {
        return Err("--bots needs four bots, e.g. hard,normal,normal,normal".into());
    }
    let mut cfgs = Vec::new();
    for s in &specs {
        cfgs.push(crate::spec::parse_spec(s)?);
    }
    let mut bots: [Box<dyn Bot>; 4] =
        std::array::from_fn(|s| make_bot_with(&cfgs[s], bot_seed(args.seed, s)));
    let stats = play_game(Rules::default(), args.seed, &mut bots, None, 200);
    for (i, p) in stats.round_points.iter().enumerate() {
        println!("round {:>2}: {:?}", i + 1, p);
    }
    println!(
        "final {:?}  winners {:?}  moons {:?}",
        stats.final_scores, stats.winners, stats.moons
    );
    if let Some(out) = &args.out {
        std::fs::write(out, stats.record.to_json())
            .map_err(|e| format!("cannot write {out}: {e}"))?;
        println!("saved {out}");
    }
    Ok(())
}
