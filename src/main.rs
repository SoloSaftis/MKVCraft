#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! MKVCraft: reads Blu-ray discs, disc folders and disc image files, shows their
//! titles and tracks, and saves the ticked ones as MKV files.

// Preserve the early implementation's reference vectors for comparison only.
#[cfg(test)]
mod aacs;
mod aacs_pipeline;
mod ai;
mod ai_ui;
mod bd;
mod benchmark;
mod benchmark_ui;
mod bits;
mod codecs;
mod database_update;
mod disc_info;
mod drive_tools;
mod episodes;
mod firmware;
mod firmware_archive;
mod image;
mod lang;
#[cfg(any(target_os = "linux", test))]
mod linux_drive;
#[cfg(target_os = "linux")]
mod linux_libre;
mod look;
mod lookup;
#[cfg(any(target_os = "macos", test))]
mod mac_drive;
#[cfg(any(target_os = "macos", test))]
mod mac_libre;
#[cfg(target_os = "macos")]
mod mac_native;
#[cfg(any(target_os = "macos", test))]
mod macos;
mod mcp;
mod mcp_access;
mod mcp_jobs;
mod mcp_setup;
mod mcp_ui;
mod mkv;
#[cfg(feature = "mmbd")]
mod mmbd;
mod movie;
mod names;
mod optimizer;
mod optimizer_ui;
mod rip;
mod select;
mod settings;
mod source;
mod track_menu;
mod ts;
mod udf;
mod ui;
mod updates;
mod vfs;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn print_disc(disc: &bd::Disc) {
    println!("Type: {}", disc.kind.text());
    println!("Label: {}", disc.label);
    println!("Protection: {}", disc.protection.text());
    if let Some(art) = &disc.cover {
        println!("Cover: {} ({} bytes)", art.name, art.bytes.len());
    }
    for t in &disc.titles {
        println!(
            "Title {} [{}] {} {} chapters={} parts={} file={}",
            t.index,
            t.source,
            bd::format_duration(t.duration),
            bd::format_size(t.size),
            t.chapters.len(),
            t.items.len(),
            t.file_name
        );
        for tr in &t.tracks {
            println!(
                "  [{}] pid={:#06x} {} lang={:?} weight={} found={}",
                if tr.selected { "x" } else { " " },
                tr.pid,
                rip::track_label(tr),
                tr.lang,
                tr.weight,
                tr.detail.is_some()
            );
        }
    }
    for s in &disc.skipped {
        println!("Skipped {s}");
    }
}

/// The command-line modes, used for testing without the window. Returns the exit code.
fn command_line(args: &[String]) -> Option<i32> {
    if args.first().is_some_and(|s| s == "--benchmark-file") {
        return Some(match benchmark::cli(&args[1..]) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        });
    }
    if args.first().is_some_and(|s| s == "--mcp") {
        return Some(match mcp::run(&args[1..]) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("{error}");
                2
            }
        });
    }
    #[cfg(target_os = "linux")]
    if args
        .first()
        .is_some_and(|s| s == "--install-libredrive-helper")
    {
        if args.len() > 2 {
            return Some(2);
        }
        // Without a path, use the publisher's archive shipped with this package.
        let installed = match args.get(1) {
            Some(path) => linux_libre::install_compat(std::path::Path::new(path)),
            None => linux_libre::install_bundled(),
        };
        return Some(match installed {
            Ok(()) => {
                println!(
                    "Verified the private MakeMKV 2.0.0 diagnostic. System MakeMKV unchanged."
                );
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        });
    }
    #[cfg(target_os = "macos")]
    if args.first().is_some_and(|s| s == "--check-libredrive") {
        if args.len() != 1 {
            return Some(2);
        }
        return Some(match mac_libre::check_helper() {
            Ok(v) => {
                println!("Verified MakeMKV {v} Mac diagnostic. No drive was queried.");
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        });
    }
    #[cfg(target_os = "linux")]
    if args.first().is_some_and(|s| s == "--check-libredrive") {
        if args.len() != 1 {
            return Some(2);
        }
        return Some(match linux_libre::check_helper() {
            Ok(selected) => {
                println!(
                    "Verified MakeMKV {selected} and loaded the Linux diagnostic. No drive was queried."
                );
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        });
    }
    // Dispatch before settings or hardware discovery. There is no device argument.
    if args.first().is_some_and(|s| s == "--firmware-self-test") {
        if args.len() != 1 {
            return Some(2);
        }
        return Some(match firmware::self_test() {
            Ok(report) => {
                println!("{report}");
                0
            }
            Err(err) => {
                eprintln!("{err}");
                1
            }
        });
    }
    let settings = settings::Settings::load();
    let opts = settings.scan_options();
    let open = |path: &str| -> Result<bd::Disc, String> {
        source::scan(
            source::open_path_logged(Path::new(path), &mut |s| println!("{s}"))?,
            &opts,
            &mut |s| println!("{s}"),
        )
    };
    match args.first().map(|s| s.as_str()) {
        // `--drives` lists the disc drives and what they say about themselves; `--eject D:`
        // opens a drive.
        Some("--drive-info") => {
            let mut found = false;
            let drives = source::optical_drives();
            if drives.is_empty() {
                eprintln!("No optical drive detected. Check the connection and device access.");
            }
            for d in drives {
                println!("{} {}", d.letter, d.info.name());
                match firmware::libre(&d) {
                    Ok(info) => {
                        found = true;
                        for (field, value) in firmware::LABELS.iter().zip(info.values) {
                            println!("{field}: {value}");
                        }
                    }
                    Err(e) => println!("Unavailable. {e}"),
                }
            }
            Some(if found { 0 } else { 1 })
        }
        Some("--drives") => {
            let drives = source::optical_drives();
            if drives.is_empty() {
                println!("No disc drive found.");
            }
            for d in drives {
                println!("{}", d.list_text());
                println!(
                    "  maker={:?} model={:?} firmware={:?} connection={:?}",
                    d.info.maker, d.info.model, d.info.firmware, d.info.bus
                );
                println!(
                    "  reads: {}",
                    if d.info.reads_known {
                        d.info.reads_text()
                    } else {
                        "(the drive did not say)".into()
                    }
                );
                println!(
                    "  serial number: {:?} | firmware date: {:?}",
                    d.info.serial, d.info.firmware_date
                );
                println!(
                    "  protection standard the drive states: {}",
                    d.info
                        .protection
                        .map(|p| p.text())
                        .unwrap_or_else(|| "none stated".into())
                );
                println!(
                    "  disc: {} | files mounted: {} | file system: {:?} | label: {:?}",
                    d.media_text(),
                    d.has_disc,
                    d.file_system,
                    d.label
                );
            }
            Some(0)
        }
        Some("--eject") if args.len() >= 2 => Some(match source::eject(&args[1]) {
            Ok(()) => {
                println!("Drive {} was asked to eject.", args[1]);
                0
            }
            Err(e) => {
                println!("Error: {e}");
                1
            }
        }),
        // A bounded read-only check for drive compatibility, without creating a backup.
        Some("--check-disc") if args.len() >= 2 => {
            let result = open(&args[1]).and_then(|disc| {
                print_disc(&disc);
                if disc.protection.locked {
                    return Err("The disc is locked or unreadable.".into());
                }
                source::check_samples(&disc, &mut |s| println!("{s}"))
            });
            Some(match result {
                Ok(()) => 0,
                Err(e) => {
                    println!("Check failed: {e}");
                    1
                }
            })
        }
        // `--close-tray D:` pulls the tray of a drive back in.
        Some("--close-tray") if args.len() >= 2 => Some(match source::close_tray(&args[1]) {
            Ok(()) => {
                println!("Drive {} was asked to close its tray.", args[1]);
                0
            }
            Err(e) => {
                println!("Error: {e}");
                1
            }
        }),
        Some("--scan") if args.len() >= 2 => Some(match open(&args[1]) {
            Ok(d) => {
                print_disc(&d);
                0
            }
            Err(e) => {
                println!("Error: {e}");
                1
            }
        }),
        #[cfg(feature = "mmbd")]
        Some("--probe-libmmbd") => {
            match mmbd::probe(&mut |s| println!("  {s}")) {
                Some(path) => println!(
                    "Found a candidate libmmbd export in {}. Diagnostic only.",
                    path.display()
                ),
                None => println!(
                    "No matching libmmbd export found in the standard installation folders."
                ),
            }
            Some(0)
        }
        #[cfg(not(feature = "mmbd"))]
        Some("--probe-libmmbd") => {
            println!("This build does not include the libmmbd diagnostic.");
            println!("Rebuild with `cargo build --features mmbd` to enable it (needs an installed MakeMKV).");
            Some(0)
        }
        Some("--save") | Some("--backup") if args.len() >= 3 => {
            let mut disc = match open(&args[1]) {
                Ok(d) => d,
                Err(e) => {
                    println!("Error: {e}");
                    return Some(1);
                }
            };
            if let Some(which) = args.get(3).and_then(|s| s.parse::<usize>().ok()) {
                for t in disc.titles.iter_mut() {
                    t.selected = t.index == which;
                }
            }
            if args.iter().any(|a| a == "--all-tracks") {
                for t in disc.titles.iter_mut() {
                    for tr in t.tracks.iter_mut() {
                        tr.selected = tr.codec.can_save();
                    }
                }
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let cancel = AtomicBool::new(false);
            let dir = PathBuf::from(&args[2]);
            if args[0] == "--save" {
                rip::save_titles(&disc, &dir, &settings.rip_options(), &cancel, &tx, &|| {});
            } else {
                rip::backup_disc(&disc, &dir, &settings.rip_options(), &cancel, &tx, &|| {});
            }
            let mut code = 1;
            for e in rx.try_iter() {
                match e {
                    rip::Event::Log(s) => println!("{s}"),
                    rip::Event::Finished { saved, failed, .. } => {
                        println!("Finished: {saved} saved, {failed} failed");
                        code = if failed == 0 && saved > 0 { 0 } else { 1 };
                    }
                    rip::Event::Progress { .. } => {}
                }
            }
            Some(code)
        }
        _ => None,
    }
}

/// How the window is drawn, set so a picture never tears or flickers:
///  * present only in step with the screen's refresh (hard vsync), so a half-drawn picture is
///    never shown and there is no tearing line;
///  * draw on a real graphics card, never on the slow software fallback, which can shimmer.
fn steady_graphics() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::wgpu;
    let mut cfg = eframe::egui_wgpu::WgpuConfiguration::default();
    cfg.surface.present_mode = wgpu::PresentMode::AutoVsync;
    cfg.surface.desired_maximum_frame_latency = Some(2);
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut cfg.wgpu_setup {
        setup.power_preference = wgpu::PowerPreference::HighPerformance;
        // Pick a real graphics card; only fall back to a software renderer when there is no
        // other, and say so.
        setup.native_adapter_selector = Some(std::sync::Arc::new(
            |adapters: &[wgpu::Adapter], _surface| {
                let is_hardware =
                    |a: &wgpu::Adapter| a.get_info().device_type != wgpu::DeviceType::Cpu;
                adapters
                .iter()
                .find(|a| is_hardware(a) && a.get_info().backend == if cfg!(target_os="macos"){wgpu::Backend::Metal}else{wgpu::Backend::Vulkan})
                .or_else(|| adapters.iter().find(|a| is_hardware(a) && a.get_info().backend == wgpu::Backend::Dx12))
                .or_else(|| adapters.iter().find(|a| is_hardware(a)))
                .or_else(|| {
                    eprintln!("No graphics card was found; falling back to software drawing, which may be slow.");
                    adapters.first()
                })
                .cloned()
                .ok_or_else(|| "no graphics adapter at all".to_string())
            },
        ));
    }
    cfg
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--video-optimizer"] {
        if let Err(e) = optimizer_ui::open() {
            eprintln!("Cannot start Video Optimizer: {e}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(code) = command_line(&args) {
        std::process::exit(code);
    }
    // `--screenshot <file.png>` draws the window, saves its picture and exits;
    // `--open <path>` (or a bare path) opens a source straight away; `--theme dark|light|auto`
    // picks the look for this run.
    if matches!(
        args.first().map(String::as_str),
        Some("--drivecraft-window" | "--drivecraft-inspect")
    ) {
        let inspect_only = args[0] == "--drivecraft-inspect";
        if args.len() != 2
            || !(args[1] == "offline"
                || (args[1].len() == 64 && args[1].bytes().all(|b| b.is_ascii_hexdigit())))
        {
            std::process::exit(2)
        }
        let token = args[1].clone();
        let viewport = crate::look::native_window()
            .with_title("MKVCraft · DriveCraft")
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../packaging/mkvcraft.png"))
                    .expect("embedded icon"),
            )
            .with_inner_size([980., 590.])
            .with_min_inner_size([460., 400.]);
        let opts = eframe::NativeOptions {
            viewport,
            wgpu_options: steady_graphics(),
            ..Default::default()
        };
        if let Err(e) = eframe::run_native(
            "MKVCraft DriveCraft",
            opts,
            Box::new(move |cc| Ok(Box::new(drive_tools::Window::new(cc, token, inspect_only)))),
        ) {
            eprintln!("Cannot open DriveCraft: {e}");
            std::process::exit(1)
        }
        return;
    }
    let mut screenshot = None;
    let mut open = None;
    let mut view = None;
    let mut theme = None;
    // `--ui-test <report.txt>` runs the window's self-test: every screen, frame by frame.
    let mut test_report = None;
    let mut test_pictures = None;
    let mut test_save = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--screenshot" if i + 1 < args.len() => {
                screenshot = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--view" if i + 1 < args.len() => {
                view = Some(args[i + 1].clone());
                i += 1;
            }
            "--theme" if i + 1 < args.len() => {
                theme = match args[i + 1].as_str() {
                    "dark" => Some(settings::ThemeChoice::Dark),
                    "light" => Some(settings::ThemeChoice::Light),
                    _ => Some(settings::ThemeChoice::Auto),
                };
                i += 1;
            }
            "--ui-test" if i + 1 < args.len() => {
                test_report = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--ui-test-pictures" if i + 1 < args.len() => {
                test_pictures = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--ui-test-save" if i + 1 < args.len() => {
                test_save = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--open" if i + 1 < args.len() => {
                open = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            other if !other.starts_with("--") && open.is_none() => {
                open = Some(PathBuf::from(other))
            }
            _ => {}
        }
        i += 1;
    }
    let mut viewport = crate::look::native_window()
        .with_title("MKVCraft")
        .with_icon(
            eframe::icon_data::from_png_bytes(include_bytes!("../packaging/mkvcraft.png"))
                .expect("embedded MKVCraft icon"),
        )
        .with_inner_size([1040.0, 700.0])
        .with_min_inner_size([760.0, 480.0]);
    if screenshot.is_some() || test_report.is_some() {
        if screenshot.is_some() && view.as_deref() == Some("chat") {
            viewport = viewport
                .with_min_inner_size([440., 460.])
                .with_inner_size([660., 700.]);
        }
        if screenshot.is_some() && view.as_deref() == Some("benchmark") {
            viewport = viewport
                .with_min_inner_size([540., 460.])
                .with_inner_size([760., 680.]);
        }
        // A check must not get in the person's way: no focus, and behind other windows.
        viewport = viewport.with_active(false);
        #[cfg(windows)]
        {
            viewport = viewport.with_window_level(eframe::egui::WindowLevel::AlwaysOnBottom);
        }
    }
    let options = eframe::NativeOptions {
        viewport,
        wgpu_options: steady_graphics(),
        ..Default::default()
    };
    #[cfg(target_os = "macos")]
    let options = if screenshot.is_some() || test_report.is_some() {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        eframe::NativeOptions {
            event_loop_builder: Some(Box::new(|builder| {
                builder.with_activate_ignoring_other_apps(false);
            })),
            ..options
        }
    } else {
        options
    };
    let shot = screenshot.map(ui::Screenshot::new);
    // In the self-test the source is opened by the test itself, part of the way through.
    let walk =
        test_report.map(|report| ui::Walk::new(report, test_pictures, open.take(), test_save));
    let result = eframe::run_native(
        "MKVCraft",
        options,
        Box::new(move |cc| Ok(Box::new(ui::App::new(cc, open, shot, view, theme, walk)))),
    );
    if let Err(e) = result {
        eprintln!("The window could not be opened: {e}");
        std::process::exit(1);
    }
}

/// Optional hardware smoke test. Save five seconds into a fresh test directory,
/// verify the MKV, and remove only the sample created by this run.
#[cfg(test)]
#[test]
#[ignore = "requires a local disc supplied with DISC2MKV_TEST_DISC"]
fn local_disc_sample() {
    let root = std::env::var_os("DISC2MKV_TEST_DISC").expect("disc path");
    let mut settings = settings::Settings::load();
    if let Ok(path) = std::env::var("MKVCRAFT_TEST_KEYS") {
        settings.keys_path = path;
    }
    let src = source::open_path_logged(Path::new(&root), &mut |_| {}).unwrap();
    let disc = source::scan(src, &settings.scan_options(), &mut |s| println!("{s}")).unwrap();
    assert!(!disc.protection.locked);
    let mut title = disc.titles[bd::main_title(&disc.titles).unwrap()].clone();
    title.items.truncate(1);
    let part = &mut title.items[0];
    title.duration = 5 * bd::TICKS_45K;
    part.out_time = Some(part.in_time.unwrap() + title.duration as u32);
    title.chapters = vec![0];
    let mut audio = false;
    for track in &mut title.tracks {
        track.selected = match track.kind {
            codecs::Kind::Audio => !std::mem::replace(&mut audio, true),
            codecs::Kind::Video => true,
            _ => false,
        };
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("disc-sample-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let out = dir.join("sample.mkv");
    let result = rip::save_title(
        &disc,
        &title,
        &out,
        &settings.rip_options(),
        &AtomicBool::new(false),
        &mut |s| println!("{s}"),
        &mut |_| {},
    );
    if result.is_ok() {
        if let Some(art) = &disc.cover {
            use std::io::Read;
            let mut header = Vec::new();
            std::fs::File::open(&out)
                .unwrap()
                .take(20 << 20)
                .read_to_end(&mut header)
                .unwrap();
            assert!(header
                .windows(art.name.len())
                .any(|bytes| bytes == art.name.as_bytes()));
            assert!(header
                .windows(art.bytes.len())
                .any(|bytes| bytes == art.bytes.as_slice()));
            println!("Embedded cover verified, {} bytes", art.bytes.len());
        }
    }
    if result.is_ok() && std::env::var_os("DISC2MKV_KEEP_SAMPLE").is_some() {
        println!("Test sample saved to {}", out.display());
    } else {
        if out.exists() {
            std::fs::remove_file(&out).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }
    let report = result.unwrap();
    println!(
        "Five-second MKV read back successfully. Track frame counts: {:?}",
        report.tracks.iter().map(|t| t.frames).collect::<Vec<_>>()
    );
    assert!(report.left_out.is_empty());
    assert!(report.tracks.iter().all(|track| track.frames > 0));
    assert_eq!(report.stats.scrambled, 0);
    assert_eq!(report.missing_ticks, 0);
    assert_eq!(report.stats.sync_losses, 0);
}
