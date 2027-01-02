//! On-demand measurement utility, never part of the normal test run.
use super::*;

#[test]
#[ignore = "on-demand measurement utility; run only for the anchor timing report"]
fn anchor_spawn_overhead_is_measured() {
    let mut host_load = [0f64; 3];
    // SAFETY: getloadavg writes at most three initialized doubles here.
    assert_eq!(unsafe { libc::getloadavg(host_load.as_mut_ptr(), 3) }, 3);
    let output = std::env::var_os("EFFIGY_KERNEL_ANCHOR_BENCH");
    assert!(
        output.is_none() || !cfg!(debug_assertions),
        "acceptance benchmark requires --release"
    );
    let samples = if output.is_some() { 24 } else { 2 };
    let load: usize = std::env::var("EFFIGY_KERNEL_ANCHOR_LOAD")
        .unwrap_or_else(|_| "0".into())
        .parse()
        .unwrap();
    assert!(load <= 4, "bound this proof's owned CPU load");
    let _load: Vec<_> = (0..load)
        .map(|_| {
            OwnedChild(
                Command::new("/usr/bin/yes")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            )
        })
        .collect();
    let home = home();
    let spec = ProcessSpec {
        argv: vec![
            executable_path().into_os_string(),
            "anchor-no-children".into(),
        ],
        cwd: home.path().into(),
        env: BTreeMap::new(),
        grace: Duration::ZERO,
        lifetime: Lifetime::Finite(Duration::from_secs(1)),
        terminal: Terminal::None,
        label: "overhead".into(),
    };
    let image_path = std::env::var_os("EFFIGY_KERNEL_ANCHOR_IMAGE")
        .map(PathBuf::from)
        .unwrap_or_else(executable_path);
    let executable = Executable::capture(&image_path).unwrap();
    let mut baseline = Vec::new();
    let mut anchored = Vec::new();
    let mut added = Vec::new();
    // Paired samples alternate order; two complete pairs warm both paths.
    for pair in 0..samples + 2 {
        let mut times = [0i64; 2];
        for enabled in if pair % 2 == 0 {
            [false, true]
        } else {
            [true, false]
        } {
            let cx = self::cx();
            let started = Instant::now();
            let image =
                enabled.then(|| crate::supervise::anchor::Image::prepare(&executable).unwrap());
            let mut child = if enabled {
                spawn::Blocked::fork(
                    &spec,
                    "overhead",
                    cx.operation(),
                    image.as_ref().unwrap(),
                    None,
                    None,
                )
            } else {
                spawn::Blocked::fork_with_nonce(
                    &spec,
                    "EFFIGY_PROBE_NONCE",
                    "overhead",
                    cx.operation(),
                )
            }
            .unwrap();
            let r = ProcessReceipt {
                identity: fixture_identity(child.pid),
                pgid: child.pid,
                nonce: "overhead".into(),
                grace_millis: 0,
            };
            let anchor = child.anchor.map(fixture_identity);
            let mut fixture = AnchorFixture(vec![r.identity.clone()]);
            fixture.0.extend(anchor.clone());
            child.go().unwrap();
            child.executed(cx.operation()).unwrap();
            times[usize::from(enabled)] = started.elapsed().as_micros() as i64;
            let mut exit = None;
            wait(|| {
                exit = spawn::reap(child.pid).unwrap();
                exit.is_some()
            });
            assert_eq!(
                exit.unwrap().code,
                0,
                "the workload must have no hidden child"
            );
            assert!(matches!(
                anchor::stop(
                    &r,
                    anchor.as_ref(),
                    &cx.operation().cleanup(Duration::from_secs(2)).unwrap()
                ),
                Observed::Verified(..) | Observed::Absent(_)
            ));
        }
        if pair >= 2 {
            baseline.push(times[0]);
            anchored.push(times[1]);
            added.push(times[1] - times[0]);
        }
    }
    baseline.sort();
    anchored.sort();
    added.sort();
    // The measurement completed: every path produced positive samples, so
    // the percentile report below cannot be an empty or zeroed table.
    assert_eq!(baseline.len(), samples);
    assert_eq!(anchored.len(), samples);
    assert!(baseline.iter().all(|&elapsed| elapsed > 0));
    assert!(anchored.iter().all(|&elapsed| elapsed > 0));
    let percentiles = |v: &[i64]| serde_json::json!({"p50_us":v[(v.len()-1)/2], "p90_us":v[(v.len()*9).div_ceil(10)-1]});
    let result = serde_json::json!({"samples":samples,"load_workers":load,"host_load":host_load,
        "release":!cfg!(debug_assertions),"image":image_path,"image_bytes":std::fs::metadata(&image_path).unwrap().len(),
        "baseline":percentiles(&baseline),"anchored":percentiles(&anchored),"added":percentiles(&added)});
    eprintln!("anchor spawn overhead: {result}");
    if let Some(path) = output {
        std::fs::write(path, result.to_string()).unwrap();
    }
}
