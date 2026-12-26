mod deviceDigest;

use deviceDigest::{latest_per_device, DeviceEvent};

fn check(condition: bool, message: &str) {
    if !condition {
        println!("CHECK_FAIL: {}", message);
        std::process::exit(1);
    }
}

fn event(device_id: &str, sequence: u64, payload: &str) -> DeviceEvent {
    DeviceEvent {
        device_id: device_id.to_string(),
        sequence,
        payload: payload.to_string(),
    }
}

fn pairs(events: &[DeviceEvent]) -> Vec<(&str, u64, &str)> {
    events
        .iter()
        .map(|event| (event.device_id.as_str(), event.sequence, event.payload.as_str()))
        .collect()
}

fn main() {
    let events = vec![
        event("sensor-a", 1, "a1"),
        event("sensor-b", 2, "b2"),
        event("sensor-a", 3, "a3"),
        event("sensor-b", 4, "b4"),
        event("sensor-c", 2, "c2"),
        event("sensor-a", 2, "a2"),
    ];
    let latest = latest_per_device(events);
    let actual = pairs(&latest);
    check(
        actual
            == vec![
                ("sensor-c", 2, "c2"),
                ("sensor-a", 3, "a3"),
                ("sensor-b", 4, "b4"),
            ],
        &format!("unexpected digest: {:?}", actual),
    );

    let single = latest_per_device(vec![event("x", 10, "old"), event("x", 11, "new")]);
    let single_pairs = pairs(&single);
    check(
        single_pairs == vec![("x", 11, "new")],
        &format!("single-device digest should keep only the newest event: {:?}", single_pairs),
    );

    let unsorted = latest_per_device(vec![
        event("y", 9, "later"),
        event("y", 4, "earlier"),
        event("z", 5, "z5"),
    ]);
    let unsorted_pairs = pairs(&unsorted);
    check(
        unsorted_pairs == vec![("z", 5, "z5"), ("y", 9, "later")],
        &format!("unsorted input gave unexpected digest: {:?}", unsorted_pairs),
    );

    println!("CHECK_OK");
}
