//! Watches the running game the way the app does and prints every status and
//! tally change with the time, for measuring against the real game:
//! `cargo run --release --example watch -- 60` (seconds to watch). With `wait`
//! after the seconds it waits for a streaming app too, and prints its URL.

use std::{sync::Arc, time::Instant};

use aoi::{Recognizer, broadcast::Cast, watch};

fn main() {
    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    let wait = std::env::args().nth(2).as_deref() == Some("wait");
    let recognizer =
        Arc::new(Recognizer::embedded().expect("the recognizer loads its embedded data"));
    let started = Instant::now();
    let watcher = watch::start(
        recognizer,
        aoi::keep::Kept::default(),
        // No phone is paired in a folder of its own.
        std::env::temp_dir().join("aoi-watch"),
        move |status, rows| {
            let at = started.elapsed().as_secs_f32();
            match rows {
                Some(aoi::watch::Update::List(list, rows)) => {
                    println!("{at:6.1}s {list:?} rows {}", rows.len());
                }
                Some(aoi::watch::Update::Students(rows)) => {
                    let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
                    println!("{at:6.1}s students {}: {}", rows.len(), names.join(" "));
                }
                Some(aoi::watch::Update::Credits(credits)) => {
                    println!("{at:6.1}s credits {credits}");
                }
                Some(aoi::watch::Update::Shops(shops)) => {
                    let sizes: Vec<String> = shops
                        .iter()
                        .map(|s| format!("{} {}", s.name, s.goods.len()))
                        .collect();
                    println!("{at:6.1}s shops {}", sizes.join(" / "));
                }
                Some(aoi::watch::Update::Phone(link)) => {
                    println!(
                        "{at:6.1}s phone {}",
                        serde_json::to_string(&link).expect("the value serializes to JSON")
                    );
                }
                Some(aoi::watch::Update::Place(place)) => println!("{at:6.1}s place {place:?}"),
                Some(aoi::watch::Update::ShopView(view)) => {
                    println!(
                        "{at:6.1}s shop_view {} cards={}",
                        view.shop,
                        view.cards.len()
                    );
                }
                Some(aoi::watch::Update::Scrimmage(seen)) => {
                    println!("{at:6.1}s scrimmage {seen:?}");
                }
                Some(aoi::watch::Update::Commission(seen)) => {
                    println!("{at:6.1}s commission {seen:?}");
                }
                Some(aoi::watch::Update::Mission(seen)) => {
                    println!("{at:6.1}s mission {seen:?}");
                }
                Some(aoi::watch::Update::Bounty(seen)) => {
                    println!("{at:6.1}s bounty {seen:?}");
                }
                Some(aoi::watch::Update::Schedule(seen)) => {
                    println!("{at:6.1}s schedule {seen:?}");
                }
                Some(aoi::watch::Update::ScheduleChosen(seen)) => {
                    println!("{at:6.1}s schedule_chosen {seen:?}");
                }
                Some(aoi::watch::Update::ScheduleRooms(seen)) => {
                    println!("{at:6.1}s schedule_rooms {seen:?}");
                }
                Some(aoi::watch::Update::Cast(Cast::Waiting { url, problem, .. })) => {
                    println!("{at:6.1}s waiting at {url} {problem:?}");
                }
                Some(aoi::watch::Update::Cast(cast)) => {
                    println!(
                        "{at:6.1}s cast {}",
                        serde_json::to_string(&cast).expect("the value serializes to JSON")
                    );
                }
                None => println!(
                    "{at:6.1}s {}",
                    serde_json::to_string(status).expect("the value serializes to JSON")
                ),
            }
        },
    );
    if wait {
        watcher.cast().start();
    }
    std::thread::sleep(std::time::Duration::from_secs(seconds));
}
