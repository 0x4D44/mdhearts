use hearts_app::bot::search::{debug_hard_weights_string, last_stats};
use hearts_app::bot::search_deep::{choose_pass_pimc, choose_pass_pimc_scored, match_win_prob};
use hearts_app::bot::{BotContext, BotDifficulty, DecisionLimit, PlayPlannerHard, UnseenTracker};
use hearts_core::model::card::Card;
use hearts_core::model::deck::Deck;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::{RoundPhase, RoundState};
use hearts_core::model::score::ScoreBoard;
use hearts_core::model::suit::Suit;
use hearts_core::model::trick::Trick;
use std::ffi::OsString;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use web_time::{Duration, Instant};

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvVarGuard {
    key: &'static str,
    prev: Option<OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var_os(key);
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, prev }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

fn build_midgame_round(seed: u64, tricks_played: usize) -> (PlayerPosition, RoundState) {
    let deck = Deck::shuffled_with_seed(seed);
    let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    for _ in 0..(tricks_played * 4) {
        let to_play = round
            .current_trick()
            .plays()
            .last()
            .map(|p| p.position.next())
            .unwrap_or_else(|| round.current_trick().leader());
        let legal = round.legal_cards(to_play);
        if legal.is_empty() {
            break;
        }
        round.play_card(to_play, legal[0]).unwrap();
    }
    let seat = round.current_trick().leader();
    (seat, round)
}

#[test]
fn met_exact_terminal_ties_symmetry_and_monotonicity() {
    // 1. Exact terminal win / overtime tiebreaker / loss
    assert_eq!(match_win_prob([63, 88, 104, 75], 0), 1.0);
    assert_eq!(match_win_prob([63, 88, 104, 75], 1), 0.0);
    assert_eq!(match_win_prob([63, 88, 104, 75], 2), 0.0);
    assert_eq!(match_win_prob([63, 88, 104, 75], 3), 0.0);

    // 2-way overtime tiebreaker -> symmetric equity for tied leaders, realistic positive equity
    // for close 3rd seat (`85`, 9 pts behind), and probabilities summing to 1.0
    let p_ot0 = match_win_prob([76, 76, 102, 85], 0);
    let p_ot1 = match_win_prob([76, 76, 102, 85], 1);
    let p_ot2 = match_win_prob([76, 76, 102, 85], 2);
    let p_ot3 = match_win_prob([76, 76, 102, 85], 3);
    assert!((p_ot0 - p_ot1).abs() < 1e-6);
    assert!(
        p_ot0 > 0.40 && p_ot0 < 0.50,
        "tied leaders expected ~0.46, got {p_ot0}"
    );
    assert!(
        p_ot3 > 0.03 && p_ot3 < 0.15,
        "close 3rd seat expected positive OT equity, got {p_ot3}"
    );
    assert!(
        p_ot2 < 0.01,
        "26-pt trailing seat expected tiny moon-only OT equity, got {p_ot2}"
    );
    assert!((p_ot0 + p_ot1 + p_ot2 + p_ot3 - 1.0).abs() < 1e-5);

    // 3-way and 4-way ties
    let p_3way0 = match_win_prob([80, 80, 101, 80], 0);
    let p_3way1 = match_win_prob([80, 80, 101, 80], 1);
    let p_3way2 = match_win_prob([80, 80, 101, 80], 2);
    let p_3way3 = match_win_prob([80, 80, 101, 80], 3);
    assert!((p_3way0 - p_3way1).abs() < 1e-6 && (p_3way0 - p_3way3).abs() < 1e-6);
    assert!(p_3way0 > 0.30 && p_3way0 <= (1.0 / 3.0) + 1e-6);
    assert!((p_3way0 + p_3way1 + p_3way2 + p_3way3 - 1.0).abs() < 1e-5);
    assert!((match_win_prob([100, 100, 100, 100], 2) - 0.25).abs() < 1e-6);

    // Overtime (all >= 100)
    assert_eq!(match_win_prob([102, 105, 108, 110], 0), 1.0);
    let p_allot0 = match_win_prob([102, 102, 108, 110], 0);
    let p_allot1 = match_win_prob([102, 102, 108, 110], 1);
    let p_allot2 = match_win_prob([102, 102, 108, 110], 2);
    let p_allot3 = match_win_prob([102, 102, 108, 110], 3);
    assert!((p_allot0 - p_allot1).abs() < 1e-6 && p_allot0 > 0.35 && p_allot0 < 0.50);
    assert!(p_allot2 > p_allot3 && p_allot3 > 0.005);
    assert!((p_allot0 + p_allot1 + p_allot2 + p_allot3 - 1.0).abs() < 1e-5);

    // 2. Symmetry: equal scores -> exact 0.25, and probabilities always sum to ~1.0
    for s in [0u32, 15, 37, 50, 74, 88, 95, 99] {
        for seat in 0..4u8 {
            let p = match_win_prob([s, s, s, s], seat);
            assert!(
                (p - 0.25).abs() < 1e-4,
                "symmetric [{s};4] seat {seat} expected ~0.25, got {p}"
            );
        }
    }
    let test_boards: [[u32; 4]; 8] = [
        [0, 10, 20, 30],
        [15, 42, 67, 89],
        [60, 88, 92, 75],
        [70, 75, 95, 80],
        [95, 40, 60, 70],
        [20, 40, 92, 60],
        [5, 5, 95, 95],
        [99, 98, 97, 96],
    ];
    for &b in &test_boards {
        let sum: f32 = (0..4u8).map(|s| match_win_prob(b, s)).sum();
        assert!(
            (sum - 1.0).abs() < 1e-3,
            "win probs for {b:?} must sum to ~1.0, got {sum}"
        );
    }

    // 3. Monotonicity in own score: increasing scores[seat] never increases win probability
    for &base in &test_boards {
        for seat in 0..4u8 {
            let mut prev = 1.0f32;
            for v in 0..=105u32 {
                let mut sc = base;
                sc[seat as usize] = v;
                let p = match_win_prob(sc, seat);
                assert!(
                    p <= prev + 1e-5,
                    "MET must be monotonically non-increasing in own score: board={sc:?} seat={seat} v={v} p={p} > prev={prev}"
                );
                prev = p;
            }
        }
    }

    // 4. Strategic match scenarios:
    // (a) Guaranteed win taking 3 pts ([60,88,92,75] -> [63,88,104,75] = 1.0) beats ducking ([60,88,92,75] or [60,88,99,75])
    let p_lock_win = match_win_prob([63, 88, 104, 75], 0);
    let p_duck_cont = match_win_prob([60, 88, 92, 75], 0);
    let p_duck_99 = match_win_prob([60, 88, 99, 75], 0);
    assert_eq!(p_lock_win, 1.0);
    assert!(p_duck_cont < 0.98 && p_lock_win > p_duck_cont);
    assert!(p_duck_99 < 1.0 && p_lock_win > p_duck_99);

    // (b) Overtime tiebreaker ([70,75,95,80] -> [76,76,102,80] ~0.42) strictly beats outright loss ([76,75,102,80] = 0.0)
    let p_tie_ot = match_win_prob([76, 76, 102, 80], 0);
    assert!(
        p_tie_ot > 0.35 && p_tie_ot < 0.50,
        "overtime tie leader expected ~0.42, got {p_tie_ot}"
    );
    assert!(
        match_win_prob([76, 76, 102, 80], 3) > 0.10,
        "4-pt trailing seat in overtime must have realistic equity"
    );
    assert_eq!(match_win_prob([76, 75, 102, 80], 0), 0.0);

    // (c) Kingmaker avoidance: [20,40,92,60], East (seat 1) busting South at 105 -> 0.0 vs continuing > 0.0
    assert_eq!(match_win_prob([20, 40, 105, 60], 1), 0.0);
    assert!(match_win_prob([20, 40, 92, 60], 1) > 0.05);
    assert!(match_win_prob([20, 40, 99, 60], 1) > 0.0);

    // (d) Dynamic in-round leader: base [30, 32, 60, 70] -> if North takes 20 pts ([50, 32, 60, 70]),
    // East is now the leader even though North started lower!
    assert!(match_win_prob([50, 32, 60, 70], 1) > match_win_prob([50, 32, 60, 70], 0));
}

#[test]
fn endgame_met_gladly_takes_three_points_to_lock_match_win() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Base scores: North=60, East=88, South=92, West=75.
    // 2 tricks left, North leads with A♥ + 2♣.
    // East has 3♣ + 2♥, South has A♣ + 3♥, West has 4♣ + 4♥.
    // Wait: make South bust by 8+ pts ONLY if North leads 2♣ vs takes 3 pts to bust South!
    // Cleaner 2-trick match-lock:
    // Base: North=60, East=88, South=92, West=75.
    // Trick 1 (North leads, hearts broken):
    // North: A♥, 2♣. East: 3♣, 2♦. South: A♣, Q♠ (void in hearts!). West: 4♣, 3♦.
    // Wait: if North leads A♥ -> South dumps Q♠ onto North! North gets 14 pts (74) -> nobody busts!
    // Flip it: North has 3♥, 2♦. East has 2♥, 3♦. South has A♦, 4♦ (needs 8+ pts to bust!).
    // Give South Q♠? No, give West Q♠ and void in Diamonds!
    // - North leads 3♥ (takes 3 pts?): East plays 2♥, South plays 4♥ (1 pt? No, South has 2♥):
    // Let's construct an exact 2-trick decision where:
    //   Move A (takes 3 pts for North, forces South to win Q♠ on trick 2 -> final [63, 88, 105, 75] -> North 100% WIN!)
    //   Move B (North takes 0 pts, East wins Q♠ -> final [60, 101? no, West wins Q♠ -> [60, 88, 92, 88]] -> match continues!)
    // Base: North=60, East=88, South=92, West=75.
    // Trick 1 (current trick, 3 cards played, North plays 4th!):
    //   East led 5♥, South played 4♥, West played 6♥ (trick_pts = 3, West winning with 6♥!).
    //   North holds: A♥ (overtakes -> takes 4 pts -> 64, then leads 2♦ into South's A♦ while West dumps Q♠ -> South gets 13 -> 105 -> North WINS 100%!)
    //   vs 2♥ (ducks -> West wins 3 pts -> 78, West leads 2♣ -> West keeps lead? Give West 2♣, South 3♣, East A♣, North 4♣ -> East wins and Q♠ goes to East? No, East at 88+13=101 -> North ALSO wins!).
    // Make West's follow-up lead NOT bust anyone:
    //   West holds 2♣ (lowest club!), East holds 3♣, South holds 4♣, North holds A♣!
    //   Wait: if North ducks 2♥ -> West wins 6♥ (4 pts -> West=79), West leads 2♣ -> North wins A♣ (0 pts -> [60, 88, 92, 79], match continues! North win prob ~65%).
    //   If North overtakes with A♥ -> North wins 4 pts (North=64), North leads 2♦ -> South MUST win A♦ (East 3♦, West Q♠! -> South gets 13 -> South=105! North=64 STRICTLY WINS MATCH = 100%!).
    // Check hands (2 cards left for North, 1 card left for East/South/West after Trick 1's 3 plays):
    // Wait: everyone has 2 cards at start of Trick 1, so after E/S/W played their 1st card, E/S/W have 1 card left and North has 2 cards left!
    // After Trick 1 finishes, everyone has 1 card left for Trick 2!
    // Wait: North only has 2 cards total, so North can hold {A♥, 2♥}? No, if North plays A♥, North's remaining card is 2♥; if North plays 2♥, remaining card is A♥!
    // Make it a 2-trick lead by North (everyone has 2 cards):
    //   North: A♥, 2♣
    //   East:  2♥, 3♣
    //   South: 3♥, A♣
    //   West:  4♥, Q♠ (void in clubs!)
    // Let's trace BOTH leads for North (hearts broken, base = [60, 88, 92, 75], penalties = [1, 1, 0, 0] so moon dead):
    //   - Lead A♥: North wins A♥+2♥+3♥+4♥ = 4 pts (North=65)! Then Trick 2: North leads 2♣ -> East 3♣, South wins A♣, West dumps Q♠ -> South gets 13 pts (South=105 >= 100)!
    //     Final scores: [65, 89, 105, 75] -> **North STRICTLY WINS MATCH (100%)!**
    //   - Lead 2♣: East plays 3♣, South wins A♣, West dumps Q♠ -> South gets 13 pts ALREADY?!
    //     Wait: in that one BOTH bust South! Swap West's cards so West is void in CLUBS only AFTER Trick 1:
    //   North: A♥, 2♣
    //   East:  2♥, A♣
    //   South: 3♥, K♣  (wait if North leads 2♣ -> East wins A♣ + Q♠ -> East=101 -> North wins!)
    //   We want Move B (ducking) to give the Q♠ to WEST (75 + 13 = 88, NO BUST!) while Move A (taking 4 pts) gives Q♠ to SOUTH (92 + 13 = 105, BUST -> North 100% WIN)!
    //   Easy!! Give West=60 (so 60+13=73, NO BUST!) and South=92 (92+13=105, BUST!):
    //   Base scores: North=55, East=70, South=92, West=60!
    //   Hands (2 cards each, North leads, hearts broken):
    //     North: A♥, 2♦
    //     East:  2♥, 3♦
    //     South: 3♥, A♦
    //     West:  Q♠, 4♦  (West is VOID in Hearts, holds 4♦ + Q♠!)
    //   WAIT: if North leads A♥, West dumps Q♠ on North! Not South!
    //   We want West to hold 2♣ + Q♠, South to hold A♦ + 3♥:
    //     North: A♥, 2♦
    //     East:  2♥, 3♦
    //     South: 3♥, A♦
    //     West:  4♥, Q♠  (West is void in Diamonds! Has 4♥ + Q♠!)
    //   Trace North's 2 leads:
    //     1. North leads A♥: E=2♥, S=3♥, W=4♥ -> North takes 4 pts (North=59)!
    //        Trick 2: North leads 2♦ -> E=3♦, S=A♦, W=Q♠ -> South takes 13 pts (South=105 >= 100)!
    //        Final: [59, 70, 105, 60] -> **NORTH WINS MATCH 100%!!**
    //     2. North leads 2♦: E=3♦, S=A♦, W=Q♠ -> South takes 13 pts (South=105) AND Trick 2 South leads 3♥ -> W=4♥, N=A♥ (North=59)! Same!
    //   Aha! To make Lead 2♦ NOT bust South, give South K♦ + 3♥ and West A♦ + Q♠ (wait then West wins A♦ and leads Q♠ -> West takes Q♠ = 73, NO BUST!):
    //     North: A♥, 2♦
    //     East:  2♥, 3♦
    //     South: 3♥, K♦
    //     West:  A♦, Q♠  (void in hearts? No, give West 4♥ and East Q♠? No, if West has 4♥ + A♦, West can't have Q♠ too in 2-card hand!)
    //   Use a 3-card hand? Even simpler — 2 cards, Trick 1 already has 3 hearts played!
    //     Trick 1: West led 5♦, North? No, East led 5♥, South played 4♥, West played 6♥ (trick_pts = 3, West winning!).
    //     North (4th seat) holds: A♥, 2♦ (Wait: North must follow hearts -> North holds A♥, 2♥, AND 1 more card -> 2 tricks left after this!).
    //   Even simpler with 2 cards remaining (North plays 4th on Trick 11):
    //     Base: North=55, East=70, South=92, West=58.
    //     Current Trick 11: East led 5♥, South played 4♥, West played 6♥ (trick_pts = 3, West winning!).
    //     North holds: A♥, 2♥, 2♦ (3 cards -> 2 cards after this trick)
    //     Remaining 2 cards for others (after their Trick 11 play):
    //       East:  3♦, 4♦
    //       South: A♦, 2♣
    //       West:  3♣, Q♠ (void in diamonds!)
    //   CHECK BOTH MOVES FOR NORTH ON TRICK 11:
    //     - North plays A♥ (takes 4 pts -> North=59!):
    //       Trick 12: North leads 2♦ -> East=3♦, South=A♦, West dumps Q♠ -> South takes 13 pts (South=105 >= 100)!
    //       Trick 13: South leads 2♣ -> West=3♣, North=2♥, East=4♦ -> West takes 1 pt (West=59).
    //       Final: [59, 70, 105, 59]? Give West base=62 -> Final [59, 70, 105, 63] -> **NORTH STRICTLY WINS 100%!**
    //     - North ducks 2♥ (takes 0 pts -> West wins 4 pts -> West=66!):
    //       Trick 12: West leads 3♣ (safe!) -> North dumps A♥ (1 pt), East dumps 4♦, South follows 2♣ -> West takes 1 pt (West=67)!
    //       Trick 13: West leads Q♠ -> North=2♦, East=3♦, South=A♦ -> West takes Q♠ (13 pts -> West=80)!
    //       Final: [55, 70, 92, 80] -> **NO BUST! Match continues (~68% win equity vs 100%)!**
    //   WHAT A BEAUTIFUL, CRYSTAL-CLEAR ENDGAME TEST!
    //   Under old linear utility (-100*pts), North ducks 2♥ (0 pts vs 4 pts).
    //   Under 4-player MET, North GLADLY overtakes with A♥ (taking 4 pts!) to lead 2♦, bust South at 105, and lock a 100% match win!

    let prev = {
        let mut t = Trick::new(PlayerPosition::East);
        t.play(PlayerPosition::East, Card::new(Rank::Ten, Suit::Clubs))
            .unwrap();
        t.play(PlayerPosition::South, Card::new(Rank::Seven, Suit::Hearts))
            .unwrap();
        t.play(PlayerPosition::West, Card::new(Rank::Eight, Suit::Hearts))
            .unwrap();
        t.play(PlayerPosition::North, Card::new(Rank::Jack, Suit::Clubs))
            .unwrap();
        t
    };
    let prev2 = {
        let mut t = Trick::new(PlayerPosition::North);
        t.play(PlayerPosition::North, Card::new(Rank::Nine, Suit::Hearts))
            .unwrap();
        t.play(PlayerPosition::East, Card::new(Rank::King, Suit::Hearts))
            .unwrap();
        t.play(PlayerPosition::South, Card::new(Rank::Ten, Suit::Hearts))
            .unwrap();
        t.play(PlayerPosition::West, Card::new(Rank::Jack, Suit::Hearts))
            .unwrap();
        t
    };
    let mut curr = Trick::new(PlayerPosition::East);
    curr.play(PlayerPosition::East, Card::new(Rank::Five, Suit::Hearts))
        .unwrap();
    curr.play(PlayerPosition::South, Card::new(Rank::Four, Suit::Hearts))
        .unwrap();
    curr.play(PlayerPosition::West, Card::new(Rank::Six, Suit::Hearts))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Two, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Three, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
        ]),
    ];

    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::East,
        PassingDirection::Hold,
        RoundPhase::Playing,
        curr,
        vec![prev, prev2],
        true,
    );
    // East took 4 pts in prev2, North took 2 pts in prev -> moon is dead.
    // Mark all non-remaining cards revealed + exact public voids so PIMC uniquely knows
    // East={3♣,4♣}, South={A♦,K♦}, West={3♠,Q♠} across 100% of sampled worlds.
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let remaining_opp = [
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Three, Suit::Spades),
        Card::new(Rank::Queen, Suit::Spades),
    ];
    for suit in Suit::ALL {
        for rank in Rank::ORDERED {
            let c = Card::new(rank, suit);
            if !remaining_opp.contains(&c) {
                tracker.note_card_revealed(c);
            }
        }
    }
    // East only has Clubs; South only has Diamonds; West only has Spades
    tracker.note_void(PlayerPosition::East, Suit::Diamonds);
    tracker.note_void(PlayerPosition::East, Suit::Spades);
    tracker.note_void(PlayerPosition::East, Suit::Hearts);
    tracker.note_void(PlayerPosition::South, Suit::Clubs);
    tracker.note_void(PlayerPosition::South, Suit::Spades);
    tracker.note_void(PlayerPosition::South, Suit::Hearts);
    tracker.note_void(PlayerPosition::West, Suit::Clubs);
    tracker.note_void(PlayerPosition::West, Suit::Diamonds);
    tracker.note_void(PlayerPosition::West, Suit::Hearts);

    let mut scores = ScoreBoard::new();
    scores.set_totals([55, 70, 92, 62]);

    let ctx = BotContext::new(
        PlayerPosition::North,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let legal = round.legal_cards(PlayerPosition::North);
    assert_eq!(legal.len(), 2);

    let picked = PlayPlannerHard::choose(&legal, &ctx).expect("solves");
    assert_eq!(
        picked,
        Card::new(Rank::Ace, Suit::Hearts),
        "Under MET, North must gladly overtake with A♥ (taking 4 pts) to lead 2♦, bust South at 105, and lock 100% match win!"
    );
}

#[test]
fn pass_pimc_16_candidates_three_stage_determinism_and_min_worlds_guard() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let deck = Deck::shuffled_with_seed(20261218);
    let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Left);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);

    let mut scores = ScoreBoard::new();
    scores.set_totals([45, 72, 88, 30]);

    let ctx = BotContext::new(
        PlayerPosition::North,
        &round,
        scores,
        PassingDirection::Left,
        &tracker,
        BotDifficulty::SearchLookahead,
    );

    let hand = round.hand(PlayerPosition::North).cards();
    assert_eq!(hand.len(), 13);

    // Build 18 distinct triples (should accept up to 16 and trigger 3-stage halving!)
    let mut scored: Vec<([Card; 3], i32)> = Vec::new();
    'outer: for i in 0..hand.len() {
        for j in (i + 1)..hand.len() {
            for k in (j + 1)..hand.len() {
                scored.push((
                    [hand[i], hand[j], hand[k]],
                    3000 - (scored.len() as i32) * 40,
                ));
                if scored.len() == 18 {
                    break 'outer;
                }
            }
        }
    }
    assert_eq!(scored.len(), 18);

    {
        let _det_guard = EnvVarGuard::set("MDH_HARD_DETERMINISTIC", "1");

        let p1 = choose_pass_pimc_scored(&ctx, &scored, None).expect("16-cand pass pick 1");
        let p2 = choose_pass_pimc_scored(&ctx, &scored, None).expect("16-cand pass pick 2");
        assert_eq!(
            p1, p2,
            "16-candidate 3-stage Pass PIMC must be deterministic"
        );
        assert!(
            scored[..16].iter().any(|(t, _)| *t == p1),
            "picked triple must be among the first 16 accepted candidates"
        );

        // Also verify unscored choose_pass_pimc signature stays intact
        let unscored: Vec<[Card; 3]> = scored.iter().take(12).map(|(t, _)| *t).collect();
        let u1 = choose_pass_pimc(&ctx, &unscored).expect("unscored 12-cand pass");
        let u2 = choose_pass_pimc(&ctx, &unscored).expect("unscored 12-cand pass repeat");
        assert_eq!(u1, u2);
    }

    // Min-worlds guard: an already-expired or immediately-expiring deadline must return None
    let expired_dl = Instant::now()
        .checked_sub(Duration::from_millis(1))
        .unwrap_or_else(Instant::now);
    let expired_limit = DecisionLimit {
        deadline: Some(expired_dl),
        cancel: None,
    };
    assert!(choose_pass_pimc_scored(&ctx, &scored, Some(&expired_limit)).is_none());

    let cancel = AtomicBool::new(true);
    let cancel_limit = DecisionLimit {
        deadline: None,
        cancel: Some(&cancel),
    };
    assert!(choose_pass_pimc_scored(&ctx, &scored, Some(&cancel_limit)).is_none());
}

#[test]
fn telemetry_utilization_and_active_pimc_config_surface() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (seat, round) = build_midgame_round(424242, 3);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let scores = ScoreBoard::new();
    let legal = round.legal_cards(seat);
    let ctx = BotContext::new(
        seat,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::FutureHard,
    );
    let _ = PlayPlannerHard::choose(&legal, &ctx).expect("choose succeeds");
    let st = last_stats().expect("stats recorded");
    assert!(st.utilization <= 100);

    let cfg_str = debug_hard_weights_string();
    assert!(
        cfg_str.contains("pimc_enabled=1"),
        "debug_hard_weights_string must include pimc_enabled: {cfg_str}"
    );
    assert!(
        cfg_str.contains("endgame_solver_enabled=1"),
        "debug_hard_weights_string must include endgame_solver_enabled: {cfg_str}"
    );
    assert!(
        cfg_str.contains("met_enabled=1"),
        "debug_hard_weights_string must include met_enabled=1: {cfg_str}"
    );
}
