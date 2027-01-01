# Develop c14578f64 M5 benchmark conditions

The network campaign `20270101T174034Z-m5-atmbench` used signed release binaries from revision c14578f64ea4085535d35ca52144b36321274721 on the dedicated atmbench account. At start, one-minute load was 1.74 and syspolicyd used 9.5% CPU; Photos and screensharingd were not running. At end, load averages were 9.82, 6.28, and 5.28; syspolicyd used 45% CPU. SQLite was not measured in that campaign because the harness unconditionally skips it with --bin-dir.

SQLite was measured separately using the diagnostic-only target at the same revision. At start, load was 1.47; syspolicyd used 12.4%, atm-daemon 40%, dolt 25.5%, and atm 22% CPU. At end, load averages were 6.64, 4.67, and 4.93; WindowServer used 27%, Claude Helper Renderer 23.9%, and ScreensharingAgent 12.8%. The latter appeared in the end sample and could have affected the diagnostic; its activity during measurement is unknown.

SQLite f8 diagnostic p50 was 34,340.64 admissions/s against the 35,000/s reviewed floor. This diagnostic is not a complete suite result. Its raw JSON and the original incomplete network campaign are retained unedited alongside this note.
