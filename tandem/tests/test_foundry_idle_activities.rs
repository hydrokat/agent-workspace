#![cfg(unix)]

mod common;

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::TempDir;
use tandem::foundry::tui::Runtime;
use tandem::foundry::tui::activities::schema::{ActivityRoom, MAX_FILE_BYTES, MAX_SCRIPTS};
use tandem::foundry::tui::activities::{Library, Performance, Tokens, hydrate, seed, starters};
use tandem::foundry::tui::personas::DwarfMood;

fn script(id: &str, room: &str) -> String {
    format!(
        "id = \"{id}\"\nname = \"{id}\"\nroom = \"{room}\"\nicon = \"x\"\nweight = 1\nmin_repeat = 1\nmax_repeat = 1\nparticipants = 1\n\n[[steps]]\nduration_ticks = 2\nframes = [\"a\", \"b\"]\nbubble = \"hi\"\n"
    )
}

fn load_one(text: &str) -> Library {
    let tmp = TempDir::new();
    fs::write(tmp.path().join("one.toml"), text).unwrap();
    Library::load(tmp.path())
}

fn rejected(text: &str) -> String {
    let library = load_one(text);
    assert!(library.scripts().is_empty(), "accepted: {text}");
    assert_eq!(library.warnings().len(), 1, "{:?}", library.warnings());
    library.warnings()[0].clone()
}

fn tokens() -> Tokens {
    Tokens {
        dwarf_name: "Urist Ironbeard".into(),
        other_dwarf: "Doren".into(),
        dwarf_role: "Forge Master".into(),
        tech_role: "backend developer".into(),
        last_task: "t-004".into(),
        retry_count: 2,
        prs_merged: 3,
        mood: DwarfMood::Proud,
    }
}

#[test]
fn twelve_starter_scripts_load_ten_for_quarters_and_two_for_the_pub() {
    let tmp = TempDir::new();
    seed(tmp.path()).unwrap();
    let library = Library::load(tmp.path());

    assert!(library.warnings().is_empty(), "{:?}", library.warnings());
    let rooms: Vec<ActivityRoom> = library.scripts().iter().map(|s| s.room).collect();
    assert_eq!(rooms.len(), 12);
    assert_eq!(
        rooms
            .iter()
            .filter(|r| **r == ActivityRoom::Quarters)
            .count(),
        10
    );
    assert_eq!(rooms.iter().filter(|r| **r == ActivityRoom::Pub).count(), 2);
    assert!(tmp.path().join("README.md").is_file());
    for (name, text) in starters() {
        if name.ends_with(".toml") {
            assert!(text.starts_with('#'), "{name} explains itself");
        }
    }
}

#[test]
fn the_pub_script_shares_how_the_work_went_and_how_they_feel() {
    let tmp = TempDir::new();
    seed(tmp.path()).unwrap();
    let library = Library::load(tmp.path());
    let talk = library
        .scripts()
        .iter()
        .find(|s| s.id == "pub-socializing")
        .unwrap();

    assert_eq!(talk.participants, 2);
    let said: String = talk.steps.iter().filter_map(|s| s.bubble.clone()).collect();
    for token in ["{last_task}", "{retry_count}", "{prs_merged}", "{mood}"] {
        assert!(said.contains(token), "{token}");
    }
    for mood in [
        DwarfMood::Proud,
        DwarfMood::Upbeat,
        DwarfMood::Weary,
        DwarfMood::Determined,
        DwarfMood::Relieved,
    ] {
        assert!(
            talk.steps.iter().any(|s| s.mood_bubble(mood).is_some()),
            "{mood:?}"
        );
    }
}

#[test]
fn seeding_never_overwrites_the_users_files() {
    let tmp = TempDir::new();
    let mine = tmp.path().join("sleeping.toml");
    fs::write(&mine, script("sleeping", "quarters")).unwrap();
    std::os::unix::fs::symlink("/nonexistent", tmp.path().join("snacking.toml")).unwrap();

    seed(tmp.path()).unwrap();

    assert_eq!(
        fs::read_to_string(&mine).unwrap(),
        script("sleeping", "quarters")
    );
    assert!(tmp.path().join("snacking.toml").is_symlink());
    assert!(!Path::new("/nonexistent").exists());
    assert!(tmp.path().join("brewing-tea.toml").is_file());
}

#[test]
fn a_file_added_later_is_picked_up_by_the_next_load() {
    let tmp = TempDir::new();
    let before = Library::signature(tmp.path());
    fs::write(tmp.path().join("new.toml"), script("new", "pub")).unwrap();

    assert_ne!(Library::signature(tmp.path()), before);
    assert_eq!(Library::load(tmp.path()).scripts().len(), 1);
}

#[test]
fn activity_toml_symlink_and_unknown_field_rejected() {
    let warning = rejected(&format!("command = \"sh\"\n{}", script("a", "pub")));
    assert!(warning.contains("one.toml"), "{warning}");
    rejected(&script("a", "pub").replace("bubble = \"hi\"", "exec = \"rm -rf\""));
    rejected(&script("a", "forge"));

    let tmp = TempDir::new();
    let outside = TempDir::new();
    let target = outside.path().join("real.toml");
    fs::write(&target, script("a", "pub")).unwrap();
    std::os::unix::fs::symlink(&target, tmp.path().join("link.toml")).unwrap();
    let library = Library::load(tmp.path());
    assert!(library.scripts().is_empty());
    assert!(
        library.warnings()[0].contains("link.toml"),
        "{:?}",
        library.warnings()
    );
}

#[test]
fn values_outside_their_ranges_are_rejected() {
    let good = script("a", "pub");
    assert_eq!(load_one(&good).scripts().len(), 1);
    for (from, to) in [
        ("weight = 1", "weight = 0"),
        ("weight = 1", "weight = 101"),
        ("min_repeat = 1", "min_repeat = 3"),
        ("participants = 1", "participants = 3"),
        ("duration_ticks = 2", "duration_ticks = 0"),
        ("duration_ticks = 2", "duration_ticks = 601"),
        ("frames = [\"a\", \"b\"]", "frames = []"),
        ("id = \"a\"", "id = \"../a\""),
    ] {
        rejected(&good.replace(from, to));
    }
    let long = "y".repeat(201);
    rejected(&good.replace("bubble = \"hi\"", &format!("bubble = \"{long}\"")));
}

#[test]
fn oversized_activity_toml_rejected() {
    let padded = format!(
        "{}# {}\n",
        script("a", "pub"),
        "x".repeat(MAX_FILE_BYTES as usize)
    );
    assert!(rejected(&padded).contains("64 KiB"));

    let step = "\n[[steps]]\nduration_ticks = 1\nframes = [\"a\"]\n";
    rejected(&format!("{}{}", script("a", "pub"), step.repeat(64)));

    let tmp = TempDir::new();
    for n in 0..MAX_SCRIPTS + 5 {
        fs::write(
            tmp.path().join(format!("s-{n:03}.toml")),
            script(&format!("s-{n:03}"), "pub"),
        )
        .unwrap();
    }
    let library = Library::load(tmp.path());
    assert_eq!(library.scripts().len(), MAX_SCRIPTS);
    assert!(!library.warnings().is_empty());
}

#[test]
fn a_repeated_id_is_loaded_once() {
    let tmp = TempDir::new();
    fs::write(tmp.path().join("a.toml"), script("same", "pub")).unwrap();
    fs::write(tmp.path().join("b.toml"), script("same", "pub")).unwrap();
    let library = Library::load(tmp.path());
    assert_eq!(library.scripts().len(), 1);
    assert!(library.warnings()[0].contains("b.toml"));
}

#[test]
fn activity_template_ssti_rendered_literally() {
    let hostile = "{{7*7}} ${HOME} {env} {dwarf_name!r} $(id)";
    assert_eq!(hydrate(hostile, &tokens()), hostile);

    let mut nested = tokens();
    nested.last_task = "{mood}".into();
    assert_eq!(
        hydrate(
            "{dwarf_name} did {last_task}, {retry_count}/{prs_merged}, {mood}",
            &nested
        ),
        "Urist Ironbeard did {mood}, 2/3, proud"
    );
}

#[test]
fn activity_ansi_escape_stripped() {
    let mut nasty = tokens();
    nasty.last_task = "\x1b]0;owned\x07t-9\x1b[2J\nnext".into();
    let said = hydrate("\x1b[31mhi\x1b[0m {last_task}", &nasty);
    assert_eq!(said, "hi t-9 next");
}

#[test]
fn a_performance_plays_its_steps_and_then_ends_without_any_model() {
    let library = load_one(&script("a", "pub").replace("max_repeat = 1", "max_repeat = 2"));
    let script: Arc<_> = library.scripts()[0].clone();
    let mut once = Performance::new(script.clone(), 0);
    assert_eq!(once.frame(), "a");
    assert!(!once.tick());
    assert_eq!(once.frame(), "b");
    assert!(once.tick(), "two ticks of one step, played once");

    let mut twice = Performance::new(script, 1);
    let ticks = (1..=10).find(|_| twice.tick()).unwrap();
    assert_eq!(ticks, 4);
}

#[test]
fn a_room_picks_only_its_own_activities_by_weight() {
    let tmp = TempDir::new();
    seed(tmp.path()).unwrap();
    let library = Library::load(tmp.path());

    for draw in 0..300 {
        let picked = library.pick(ActivityRoom::Pub, 2, draw).unwrap();
        assert_eq!(picked.room, ActivityRoom::Pub);
    }
    assert!(
        library.pick(ActivityRoom::Pub, 1, 0).is_none(),
        "a lone dwarf has nobody to talk to"
    );
    let ids: std::collections::BTreeSet<String> = (0..300)
        .filter_map(|draw| library.pick(ActivityRoom::Quarters, 1, draw))
        .map(|s| s.id.clone())
        .collect();
    assert_eq!(ids.len(), 10, "{ids:?}");
}

#[tokio::test]
async fn the_runtime_seeds_the_folder_and_reloads_it_when_a_file_appears() {
    // A Unix socket path has a small length limit.
    let root = std::path::PathBuf::from("/tmp")
        .join(format!("fa-{}", &uuid::Uuid::new_v4().to_string()[..8]));
    fs::create_dir_all(&root).unwrap();
    let mut runtime = Runtime::start(&root).await.unwrap();
    let dir = root.join(".factory/idle-activities");
    assert!(dir.join("sleeping.toml").is_file());

    let mut libraries = runtime.watch_activities(Duration::from_millis(20));
    let first = libraries.recv().await.unwrap();
    assert_eq!(first.scripts().len(), 12);

    fs::write(dir.join("zz-mine.toml"), script("mine", "quarters")).unwrap();
    let next = tokio::time::timeout(Duration::from_secs(5), libraries.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.scripts().len(), 13);

    runtime.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}
