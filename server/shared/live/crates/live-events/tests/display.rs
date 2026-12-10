use live_events::display_name;

#[test]
fn event_slots_read_as_network_number_and_title() {
    for (name, shown) in [
        (
            "(FLSP 079) | FloHockey: A vs B (Home) [392515] (2026-12-10 19:00:55)",
            "FloSports 79 · FloHockey: A vs B (Home)",
        ),
        ("(FLSP 641) |  (2098-12-31 08:04:30)", "FloSports 641"),
        (
            "US (ESPN+ 185) | Football: Conference Show (Conference Show) (2026-12-10 22:00:00)",
            "ESPN+ 185 · Football: Conference Show",
        ),
        (
            "US (ESPN+ 018) | Soccer: A vs. B (A vs. B (ESP)) (2026-12-09 13:50:10)",
            "ESPN+ 18 · Soccer: A vs. B",
        ),
        (
            "US (ESPN+ 014) | Surf Tour: Masters Dec 09 12:30PM ET (2026-12-09 12:30:00)",
            "ESPN+ 14 · Surf Tour: Masters",
        ),
        ("US (ESPN 323) |  (2098-12-31 08:04:06)", "ESPN 323"),
        (
            "XX+ | Event 7 | 7:30PM Games: Women`s Day #1 _ A vs. B",
            "XX+ 7 · Games: Women's Day #1 - A vs. B",
        ),
        ("XX+ | Event 84 :", "XX+ 84"),
        (
            "Sports+ | Event 1: A vs B // UK Wed 9 Dec 6:45pm // ET Wed 9 Dec 1:45pm",
            "Sports+ 1 · A vs B",
        ),
        ("OPTUS | EVENT 10:", "Optus 10"),
        ("Stan| Event 11:", "Stan 11"),
        ("League 03: 2:30PM A vs. B", "League 3 · A vs. B"),
        ("NCAAF48:", "NCAAF 48"),
        ("MILB 83:", "MiLB 83"),
        (
            "(FLSP 107) | FloWrestling: Town_ ND @ City_ ND (Mat 1) [1] (2026-12-10 20:00:00)",
            "FloSports 107 · FloWrestling: Town, ND @ City, ND (Mat 1)",
        ),
    ] {
        assert_eq!(display_name(name).as_deref(), Some(shown), "{name}");
    }
}

#[test]
fn linear_channels_have_no_event_display_name() {
    for name in ["US | News Channel HD", "UK | Sports 2", "Movie Channel"] {
        assert_eq!(display_name(name), None, "{name}");
    }
}
