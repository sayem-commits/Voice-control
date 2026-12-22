//! Integration tests for the deterministic router against a config
//! with an additional allowlisted app — the exact surface the command
//! grammar is generated from.

use std::time::{Duration, Instant};
use voice_control::config::Config;
use voice_control::router::{Intent, RouteDecision, Router};

fn router_with_spotify() -> Router {
    let text = r#"
[apps.chrome]
exe = "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"
aliases = ["chrome", "google chrome"]
allow_launch = true
allow_close = true
allow_exit = true

[apps.spotify]
exe = "C:\\Users\\you\\AppData\\Roaming\\Spotify\\Spotify.exe"
aliases = ["spotify"]
allow_launch = true
allow_close = false
allow_exit = false
"#;
    let cfg = voice_control::config::parse(text).expect("parse test config");
    Router::from_config(&cfg)
}

fn execute(router: &mut Router, text: &str, at: Instant) -> RouteDecision {
    router.route(text, 0.99, at)
}

#[test]
fn grammar_covers_required_commands() {
    let r = router_with_spotify();
    let phrases: Vec<String> = r.all_phrases().iter().map(|(p, _)| p.clone()).collect();
    for required in [
        "open chrome",
        "close chrome",
        "exit chrome",
        "back",
        "scroll up",
        "scroll down",
        "swipe up",
        "swipe down",
        "open spotify",
    ] {
        assert!(
            phrases.iter().any(|p| p == required),
            "grammar missing {required}"
        );
    }
}

#[test]
fn required_command_shapes() {
    let mut r = router_with_spotify();
    let t0 = Instant::now();
    let cases: Vec<(&str, Intent)> = vec![
        ("open Chrome", Intent::OpenApp("chrome".into())),
        ("close Chrome", Intent::CloseApp("chrome".into())),
        ("exit Chrome", Intent::ExitApp("chrome".into())),
        ("back", Intent::Back),
        ("scroll up", Intent::ScrollUp { amount: 3 }),
        ("scroll down", Intent::ScrollDown { amount: 3 }),
        ("swipe up", Intent::ScrollUp { amount: 3 }),
        ("swipe down", Intent::ScrollDown { amount: 3 }),
        ("computer, open spotify", Intent::OpenApp("spotify".into())),
    ];
    for (i, (text, want)) in cases.iter().enumerate() {
        let d = execute(&mut r, text, t0 + Duration::from_secs(i as u64 * 10));
        assert!(
            matches!(&d, RouteDecision::Execute { intent, .. } if intent == want),
            "{text} -> {d:?}, want {want:?}"
        );
    }
}

#[test]
fn non_allowlisted_spotify_close_is_routed_but_flagged_in_config() {
    // The router recognizes "close spotify" (it is in the grammar), but
    // the executor denies it because allow_close=false. Routing and
    // authorization are separate layers; this pins the router half.
    let mut r = router_with_spotify();
    let d = execute(&mut r, "close spotify", Instant::now());
    assert!(matches!(
        d,
        RouteDecision::Execute { intent: Intent::CloseApp(ref a), .. } if a == "spotify"
    ));
}

#[test]
fn builtins_cannot_be_shadowed_by_app_aliases() {
    // "back" is a builtin; even if an app aliased to "back", the
    // builtin page-navigation meaning must win for the bare phrase.
    let mut r = router_with_spotify();
    let d = execute(&mut r, "back", Instant::now());
    assert!(matches!(
        d,
        RouteDecision::Execute {
            intent: Intent::Back,
            ..
        }
    ));
}

#[test]
fn default_config_has_chrome() {
    let cfg = Config::default();
    let app = cfg.resolve_app("google chrome").expect("chrome alias");
    assert_eq!(app.id, "chrome");
    assert!(app.allow_launch && app.allow_close && app.allow_exit);
}
