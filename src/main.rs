mod config;
mod disks;
mod metrics;
mod shell;
mod smart;
mod vfs;

use chrono::Local;
use std::collections::HashSet;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use config::{Config, Lang};
use disks::{discover_physical_disks, occupied_drive_letters, PhysicalDiskInfo};
use metrics::build_drive_snapshot;
use shell::{
    build_readonly_sddl_sd, create_stop_event, detect_system_lang, enable_utf8_console,
    find_winfsp_dll, is_elevated, is_system_account, notify_drive_updated,
    notify_this_pc_updated, signal_stop_event,
};
use smart::{find_smartctl, query_drive_smart};
use vfs::{MountedDrive, WinFspApi};

struct CliArgs {
    config_path: PathBuf,
    check_only: bool,
    once: bool,
    stop: bool,
    lang_override: Option<Lang>,
}

enum ControlEvent {
    Refresh,
    Status,
    Quit,
}

fn default_config_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("config.json");
            if p.exists() {
                return p;
            }
        }
    }
    PathBuf::from("config.json")
}

fn parse_lang_arg(s: &str) -> Option<Lang> {
    match s.trim().to_ascii_lowercase().as_str() {
        "ru" | "ru-ru" | "russian" => Some(Lang::Ru),
        "en" | "en-us" | "en-gb" | "english" => Some(Lang::En),
        _ => None,
    }
}

fn print_help(lang: Lang) {
    if lang == Lang::Ru {
        println!("smart-tbw-drives — виртуальные диски TBW / S.M.A.R.T. для Проводника Windows");
        println!();
        println!("Использование:");
        println!(
            "  smart-tbw-drives.exe [--config path\\to\\config.json] [--lang ru|en] [--check] [--once] [--stop]"
        );
        println!();
        println!("Флаги:");
        println!("  --config, -c  Путь к файлу конфигурации config.json");
        println!("  --lang        Язык вывода: ru или en (по умолчанию — язык системы)");
        println!("  --check       Проверить зависимости (WinFsp, smartctl) и список дисков без монтирования");
        println!("  --once        Один раз прочитать S.M.A.R.T. и вывести сводку в консоль без монтирования");
        println!("  --stop        Корректно остановить запущенный экземпляр и размонтировать диски");
    } else {
        println!("smart-tbw-drives — virtual TBW / S.M.A.R.T. drives for Windows File Explorer");
        println!();
        println!("Usage:");
        println!(
            "  smart-tbw-drives.exe [--config path\\to\\config.json] [--lang ru|en] [--check] [--once] [--stop]"
        );
        println!();
        println!("Flags:");
        println!("  --config, -c  Path to config.json");
        println!("  --lang        Output language: ru or en (defaults to Windows UI language)");
        println!("  --check       Check dependencies (WinFsp, smartctl) and list drives without mounting");
        println!("  --once        Read S.M.A.R.T. once and print summary without mounting");
        println!("  --stop        Gracefully stop a running instance and unmount drives");
    }
}

fn parse_args() -> CliArgs {
    let mut config_path = default_config_path();
    let mut check_only = false;
    let mut once = false;
    let mut stop = false;
    let mut lang_override = None;
    let mut show_help = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" | "-c" => {
                if let Some(val) = args.next() {
                    config_path = PathBuf::from(val);
                }
            }
            "--lang" => {
                if let Some(val) = args.next() {
                    lang_override = parse_lang_arg(&val);
                }
            }
            "--check" => check_only = true,
            "--once" => once = true,
            "--stop" => stop = true,
            "--help" | "-h" => show_help = true,
            _ => {}
        }
    }

    if show_help {
        print_help(lang_override.unwrap_or_else(detect_system_lang));
        std::process::exit(0);
    }

    CliArgs {
        config_path,
        check_only,
        once,
        stop,
        lang_override,
    }
}

fn print_missing_winfsp(lang: Lang) {
    if lang == Lang::Ru {
        eprintln!("[!] Не найден драйвер WinFsp (winfsp-x64.dll).");
        eprintln!("    Без WinFsp невозможно создать виртуальные диски в Проводнике Windows.");
        eprintln!("    Установите WinFsp любым способом:");
        eprintln!("      1) Через winget (в терминале от имени администратора):");
        eprintln!("         winget install WinFsp.WinFsp");
        eprintln!("      2) Вручную с официального сайта:");
        eprintln!("         https://winfsp.dev/rel/");
        eprintln!("    После установки перезапустите программу.");
    } else {
        eprintln!("[!] WinFsp driver (winfsp-x64.dll) was not found.");
        eprintln!("    WinFsp is required to create virtual drives in Windows File Explorer.");
        eprintln!("    Install WinFsp using either method:");
        eprintln!("      1) Via winget (in an elevated terminal):");
        eprintln!("         winget install WinFsp.WinFsp");
        eprintln!("      2) Manually from the official site:");
        eprintln!("         https://winfsp.dev/rel/");
        eprintln!("    Restart this program after installation.");
    }
    eprintln!();
}

fn print_missing_smartctl(lang: Lang) {
    if lang == Lang::Ru {
        eprintln!("[!] Не найдена утилита smartctl (пакет smartmontools).");
        eprintln!("    Без smartctl программа не сможет читать данные S.M.A.R.T. и TBW.");
        eprintln!("    Установите smartmontools любым способом:");
        eprintln!("      1) Через winget (в терминале от имени администратора):");
        eprintln!("         winget install smartmontools.smartmontools");
        eprintln!("      2) Вручную со страницы релизов:");
        eprintln!("         https://github.com/smartmontools/smartmontools/releases");
        eprintln!("    (Или укажите путь к smartctl.exe в поле \"smartctl_path\" файла config.json)");
    } else {
        eprintln!("[!] smartctl (from smartmontools) was not found.");
        eprintln!("    smartctl is required to read S.M.A.R.T. and TBW metrics.");
        eprintln!("    Install smartmontools using either method:");
        eprintln!("      1) Via winget (in an elevated terminal):");
        eprintln!("         winget install smartmontools.smartmontools");
        eprintln!("      2) Manually from GitHub releases:");
        eprintln!("         https://github.com/smartmontools/smartmontools/releases");
        eprintln!("    (Or set \"smartctl_path\" in config.json)");
    }
    eprintln!();
}

fn pick_virtual_letter(
    requested: Option<char>,
    auto_letters: &[String],
    used: &mut HashSet<char>,
) -> Option<char> {
    if let Some(ch) = requested {
        if !used.contains(&ch) {
            used.insert(ch);
            return Some(ch);
        }
    }
    for s in auto_letters {
        if let Some(ch) = config::normalize_letter(s) {
            if !used.contains(&ch) {
                used.insert(ch);
                return Some(ch);
            }
        }
    }
    for ch in ('A'..='Z').rev() {
        if !used.contains(&ch) {
            used.insert(ch);
            return Some(ch);
        }
    }
    None
}

fn print_discovered_disks(disks: &[PhysicalDiskInfo], config: &Config, lang: Lang) {
    let is_ru = lang == Lang::Ru;
    let gb_u = if is_ru { "ГБ" } else { "GB" };
    let tb_u = if is_ru { "ТБ" } else { "TB" };

    if is_ru {
        println!("Найденные физические накопители ({}):", disks.len());
    } else {
        println!("Detected physical drives ({}):", disks.len());
    }
    for disk in disks {
        let ov = config.match_drive(disk);
        let size_gb = disk.size_bytes as f64 / 1_000_000_000.0;
        let label = disk.real_volume_label();
        let label_part = if label.is_empty() {
            String::new()
        } else {
            format!(" ({label})")
        };
        let tbw_part = match ov.and_then(|o| o.rated_tbw_tb) {
            Some(v) => format!(", TBW={v:.0} {tb_u}"),
            None => String::new(),
        };
        let vletter_part = match ov.and_then(|o| o.normalized_virtual_letter()) {
            Some(v) => format!(" -> {v}:"),
            None => String::new(),
        };
        let disabled_part = if ov.map(|o| !o.is_enabled()).unwrap_or(false) {
            if is_ru {
                " [отключён]"
            } else {
                " [disabled]"
            }
        } else {
            ""
        };
        let model = if disk.model.is_empty() {
            if is_ru {
                "Неизвестная модель"
            } else {
                "Unknown model"
            }
        } else {
            &disk.model
        };
        println!(
            "  • PD{} {:<8}{} | {} | {} | {:.1} {gb_u} | S/N: {}{}{}{}",
            disk.disk_number,
            disk.logical_letters_display(),
            label_part,
            disk.bus_type,
            model,
            size_gb,
            if disk.serial.is_empty() {
                "—"
            } else {
                &disk.serial
            },
            tbw_part,
            vletter_part,
            disabled_part,
        );
    }
    println!();
}

fn print_snapshot_line(label: &str, vletter: char, snap: &metrics::DriveSnapshot, lang: Lang) {
    let is_ru = lang == Lang::Ru;
    let tb_u = if is_ru { "ТБ" } else { "TB" };
    let written = snap
        .written_tb
        .map(|v| format!("{v:.2} {tb_u}"))
        .unwrap_or_else(|| "—".to_string());
    let rated = snap
        .rated_tbw_tb
        .map(|v| format!("{v:.0} {tb_u}"))
        .unwrap_or_else(|| "—".to_string());
    let rem = snap
        .remaining_tb
        .map(|v| format!("{v:.2} {tb_u}"))
        .unwrap_or_else(|| "—".to_string());
    if is_ru {
        println!(
            "  [{vletter}:] {:<24} | Записано: {written:>9} / {rated:<7} | Осталось: {rem:>9} | ({label})",
            snap.volume_label
        );
    } else {
        println!(
            "  [{vletter}:] {:<24} | Written: {written:>9} / {rated:<7} | Left: {rem:>9} | ({label})",
            snap.volume_label
        );
    }
}

fn run_check(config: &Config, config_path: &Path, loaded: bool, lang: Lang) -> ExitCode {
    let is_ru = lang == Lang::Ru;
    if is_ru {
        println!("=== Проверка окружения smart-tbw-drives ===");
        if loaded {
            println!("[OK] Конфиг загружен: {}", config_path.display());
        } else {
            println!(
                "[i] Файл {} не найден — используются настройки по умолчанию.",
                config_path.display()
            );
        }
        if is_elevated() {
            println!("[OK] Права администратора: да");
        } else {
            println!("[!] Права администратора: нет (для USB S.M.A.R.T. используйте run_as_system.bat)");
        }
    } else {
        println!("=== smart-tbw-drives Environment Check ===");
        if loaded {
            println!("[OK] Config loaded: {}", config_path.display());
        } else {
            println!(
                "[i] File {} not found — using default settings.",
                config_path.display()
            );
        }
        if is_elevated() {
            println!("[OK] Administrator privileges: yes");
        } else {
            println!("[!] Administrator privileges: no (use run_as_system.bat for USB S.M.A.R.T.)");
        }
    }

    let winfsp = find_winfsp_dll();
    match &winfsp {
        Some(p) => {
            if is_ru {
                println!("[OK] WinFsp найден: {}", p.display());
            } else {
                println!("[OK] WinFsp found: {}", p.display());
            }
        }
        None => print_missing_winfsp(lang),
    }

    let smartctl = find_smartctl(config.smartctl_path.as_deref());
    match &smartctl {
        Some(p) => {
            if is_ru {
                println!("[OK] smartctl найден: {}", p.display());
            } else {
                println!("[OK] smartctl found: {}", p.display());
            }
        }
        None => print_missing_smartctl(lang),
    }

    println!();
    let disks = discover_physical_disks();
    print_discovered_disks(&disks, config, lang);

    if let Some(ref sc) = smartctl {
        if is_ru {
            println!("Опрос S.M.A.R.T. (предпросмотр):");
        } else {
            println!("S.M.A.R.T. probe (preview):");
        }
        let now = Local::now();
        for disk in &disks {
            let ov = config.match_drive(disk);
            if ov.map(|o| !o.is_enabled()).unwrap_or(false) {
                continue;
            }
            let data = query_drive_smart(sc, disk, ov);
            let snap = build_drive_snapshot(disk, &data, ov, config, '?', now, lang);
            print_snapshot_line(&disk.model, '?', &snap, lang);
        }
        println!();
    }

    if winfsp.is_some() && smartctl.is_some() {
        if is_ru {
            println!("Готово к запуску!");
        } else {
            println!("Ready to launch!");
        }
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn main() -> ExitCode {
    enable_utf8_console();
    let args = parse_args();

    if args.stop {
        let lang = args.lang_override.unwrap_or_else(detect_system_lang);
        if signal_stop_event() {
            if lang == Lang::Ru {
                println!("[OK] Сигнал остановки отправлен.");
            } else {
                println!("[OK] Stop signal sent.");
            }
        } else if lang == Lang::Ru {
            println!("[i] Запущенный экземпляр smart-tbw-drives не найден.");
        } else {
            println!("[i] No running smart-tbw-drives instance found.");
        }
        return ExitCode::SUCCESS;
    }

    let (config, config_loaded) = match Config::load_or_default(&args.config_path) {
        Ok(res) => res,
        Err(e) => {
            eprintln!("[ERROR] {e}");
            return ExitCode::from(1);
        }
    };

    let lang = args.lang_override.unwrap_or_else(|| config.resolved_lang());
    let is_ru = lang == Lang::Ru;

    if args.check_only {
        return run_check(&config, &args.config_path, config_loaded, lang);
    }

    let smartctl = find_smartctl(config.smartctl_path.as_deref());
    if args.once {
        let Some(sc) = smartctl else {
            print_missing_smartctl(lang);
            return ExitCode::from(1);
        };
        if !is_elevated() {
            if is_ru {
                eprintln!("[!] Внимание: программа запущена без прав администратора.");
                eprintln!("    smartctl может не получить доступ к внешним USB-накопителям.");
            } else {
                eprintln!("[!] Note: running without administrator privileges.");
                eprintln!("    smartctl may be denied access to external USB drives.");
            }
            eprintln!();
        }
        let disks = discover_physical_disks();
        let now = Local::now();
        if is_ru {
            println!("=== Сводка S.M.A.R.T. / TBW ({}) ===", now.format("%Y-%m-%d %H:%M:%S"));
        } else {
            println!("=== S.M.A.R.T. / TBW Summary ({}) ===", now.format("%Y-%m-%d %H:%M:%S"));
        }
        for disk in &disks {
            let ov = config.match_drive(disk);
            if ov.map(|o| !o.is_enabled()).unwrap_or(false) {
                continue;
            }
            let data = query_drive_smart(&sc, disk, ov);
            let snap = build_drive_snapshot(disk, &data, ov, &config, '?', now, lang);
            print_snapshot_line(&disk.model, '?', &snap, lang);
        }
        return ExitCode::SUCCESS;
    }

    // Full mode: verify BOTH WinFsp and smartctl BEFORE touching any WinFsp APIs.
    let winfsp_dll = find_winfsp_dll();
    let mut missing = false;
    if winfsp_dll.is_none() {
        print_missing_winfsp(lang);
        missing = true;
    }
    if smartctl.is_none() {
        print_missing_smartctl(lang);
        missing = true;
    }
    if missing {
        return ExitCode::from(1);
    }

    let winfsp_dll = winfsp_dll.unwrap();
    let smartctl = smartctl.unwrap();

    if is_elevated() && !is_system_account() {
        if is_ru {
            eprintln!("[!] ВНИМАНИЕ: программа запущена от имени Администратора (UAC).");
            eprintln!("    Из-за изоляции сессий Windows Проводник НЕ увидит виртуальные диски!");
            eprintln!("    Запускайте run.bat обычным способом (без прав администратора)");
            eprintln!("    или используйте run_as_system.bat (от SYSTEM) для доступа к USB S.M.A.R.T.");
        } else {
            eprintln!("[!] WARNING: running elevated as Administrator (UAC).");
            eprintln!("    Due to Windows session isolation, File Explorer will NOT see virtual drives!");
            eprintln!("    Run run.bat normally (non-elevated),");
            eprintln!("    or use run_as_system.bat (NT AUTHORITY\\SYSTEM) for USB S.M.A.R.T. access.");
        }
        eprintln!();
    } else if !is_elevated() {
        if is_ru {
            println!("[i] Обычный режим пользователя: диски сразу видны в Проводнике.");
            println!("    Если внешний USB-диск не отдаёт S.M.A.R.T., используйте run_as_system.bat.");
        } else {
            println!("[i] Standard user mode: drives are immediately visible in File Explorer.");
            println!("    If an external USB drive cannot report S.M.A.R.T., use run_as_system.bat.");
        }
        println!();
    }

    let winfsp_api = match WinFspApi::load(&winfsp_dll) {
        Ok(api) => api,
        Err(e) => {
            eprintln!("[ERROR] {e}");
            return ExitCode::from(1);
        }
    };

    let sd_bytes = match build_readonly_sddl_sd() {
        Ok(sd) => sd,
        Err(e) => {
            if is_ru {
                eprintln!("[ОШИБКА] Не удалось создать дескриптор безопасности: {e}");
            } else {
                eprintln!("[ERROR] Failed to build security descriptor: {e}");
            }
            return ExitCode::from(1);
        }
    };

    println!("================================================================");
    if is_ru {
        println!("  smart-tbw-drives — виртуальные диски TBW / S.M.A.R.T.");
    } else {
        println!("  smart-tbw-drives — virtual TBW / S.M.A.R.T. drives");
    }
    println!("================================================================");
    if is_ru {
        if config_loaded {
            println!("[OK] Конфиг   : {}", args.config_path.display());
        } else {
            println!(
                "[i]  Конфиг   : {} не найден (используются значения по умолчанию)",
                args.config_path.display()
            );
        }
        println!("[OK] WinFsp   : {}", winfsp_dll.display());
        println!("[OK] smartctl : {}", smartctl.display());
        println!("[i]  Интервал : каждые {} сек.", config.refresh_interval_secs);
    } else {
        if config_loaded {
            println!("[OK] Config   : {}", args.config_path.display());
        } else {
            println!(
                "[i]  Config   : {} not found (using defaults)",
                args.config_path.display()
            );
        }
        println!("[OK] WinFsp   : {}", winfsp_dll.display());
        println!("[OK] smartctl : {}", smartctl.display());
        println!("[i]  Interval : every {} sec", config.refresh_interval_secs);
    }
    println!();

    let disks = discover_physical_disks();
    if disks.is_empty() {
        if is_ru {
            eprintln!("[ОШИБКА] Физические диски не обнаружены.");
        } else {
            eprintln!("[ERROR] No physical drives detected.");
        }
        return ExitCode::from(1);
    }

    let mut used_letters = occupied_drive_letters();
    let mut mounted: Vec<(PhysicalDiskInfo, MountedDrive)> = Vec::new();
    let now = Local::now();

    if is_ru {
        println!("Монтирование виртуальных дисков (режим: только чтение):");
    } else {
        println!("Mounting virtual drives (read-only mode):");
    }
    for disk in disks {
        let ov = config.match_drive(&disk);
        if config.only_configured_drives && ov.is_none() {
            continue;
        }
        if ov.map(|o| !o.is_enabled()).unwrap_or(false) {
            continue;
        }

        let requested = ov.and_then(|o| o.normalized_virtual_letter());
        let Some(vletter) = pick_virtual_letter(requested, &config.auto_drive_letters, &mut used_letters) else {
            if is_ru {
                eprintln!(
                    "  [!] Нет свободных букв дисков для {} ({})",
                    disk.device_path, disk.model
                );
            } else {
                eprintln!(
                    "  [!] No free drive letters available for {} ({})",
                    disk.device_path, disk.model
                );
            }
            continue;
        };

        if let Some(req) = requested {
            if req != vletter {
                if is_ru {
                    eprintln!(
                        "  [i] Буква {req}: занята, для {} выбрана свободная буква {vletter}:",
                        disk.logical_letters_display()
                    );
                } else {
                    eprintln!(
                        "  [i] Drive {req}: is in use; using free letter {vletter}: for {}",
                        disk.logical_letters_display()
                    );
                }
            }
        }

        let smart_data = query_drive_smart(&smartctl, &disk, ov);
        let snap = build_drive_snapshot(&disk, &smart_data, ov, &config, vletter, now, lang);

        match MountedDrive::mount(
            std::sync::Arc::clone(&winfsp_api),
            disk.disk_number,
            snap.clone(),
            sd_bytes.clone(),
        ) {
            Ok(drive) => {
                print_snapshot_line(&disk.model, vletter, &snap, lang);
                notify_drive_updated(vletter);
                mounted.push((disk, drive));
            }
            Err(e) => {
                eprintln!("  [ERROR] {e}");
            }
        }
    }

    if mounted.is_empty() {
        if is_ru {
            eprintln!("[ОШИБКА] Не удалось примонтировать ни одного виртуального диска.");
        } else {
            eprintln!("[ERROR] Failed to mount any virtual drives.");
        }
        return ExitCode::from(1);
    }

    notify_this_pc_updated();
    println!();
    if is_ru {
        println!("Готово! Откройте «Этот компьютер» в Проводнике.");
        println!("Команды: [r] обновить сейчас | [s] показать статус | [q] выход (или Ctrl+C)");
    } else {
        println!("Done! Open 'This PC' in File Explorer.");
        println!("Commands: [r] refresh now | [s] show status | [q] quit (or Ctrl+C)");
    }
    println!();

    let (tx, rx) = mpsc::channel::<ControlEvent>();

    // Ctrl+C handler
    let tx_ctrlc = tx.clone();
    let _ = ctrlc::set_handler(move || {
        let _ = tx_ctrlc.send(ControlEvent::Quit);
    });

    // Named stop-event listener (used by `--stop` / stop_system.bat)
    if let Some(stop_event) = create_stop_event() {
        let tx_stop = tx.clone();
        thread::spawn(move || {
            if stop_event.wait() {
                let _ = tx_stop.send(ControlEvent::Quit);
            }
        });
    }

    // Interactive stdin thread
    let tx_stdin = tx.clone();
    thread::spawn(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(cmd) => match cmd.trim().to_ascii_lowercase().as_str() {
                    "r" | "refresh" | "update" => {
                        let _ = tx_stdin.send(ControlEvent::Refresh);
                    }
                    "s" | "status" => {
                        let _ = tx_stdin.send(ControlEvent::Status);
                    }
                    "q" | "quit" | "exit" => {
                        let _ = tx_stdin.send(ControlEvent::Quit);
                        break;
                    }
                    "" => {}
                    other => {
                        if is_ru {
                            println!("Неизвестная команда: \"{other}\". Доступно: r (обновить), s (статус), q (выход)");
                        } else {
                            println!("Unknown command: \"{other}\". Available: r (refresh), s (status), q (quit)");
                        }
                        let _ = io::stdout().flush();
                    }
                },
                Err(_) => break,
            }
        }
    });

    let interval = Duration::from_secs(config.refresh_interval_secs);
    loop {
        match rx.recv_timeout(interval) {
            Ok(ControlEvent::Quit) => break,
            Ok(ControlEvent::Status) => {
                if is_ru {
                    println!("--- Текущий статус ({}) ---", Local::now().format("%H:%M:%S"));
                } else {
                    println!("--- Current Status ({}) ---", Local::now().format("%H:%M:%S"));
                }
                for (disk, drive) in &mounted {
                    print_snapshot_line(&disk.model, drive.virtual_letter, &drive.snapshot(), lang);
                }
            }
            Ok(ControlEvent::Refresh) | Err(mpsc::RecvTimeoutError::Timeout) => {
                let ts = Local::now();
                if is_ru {
                    println!("[{}] Обновление данных S.M.A.R.T. ...", ts.format("%H:%M:%S"));
                } else {
                    println!("[{}] Refreshing S.M.A.R.T. data ...", ts.format("%H:%M:%S"));
                }
                for (disk, drive) in &mounted {
                    let ov = config.match_drive(disk);
                    let smart_data = query_drive_smart(&smartctl, disk, ov);
                    let snap = build_drive_snapshot(
                        disk,
                        &smart_data,
                        ov,
                        &config,
                        drive.virtual_letter,
                        ts,
                        lang,
                    );
                    drive.update(snap.clone());
                    notify_drive_updated(drive.virtual_letter);
                    print_snapshot_line(&disk.model, drive.virtual_letter, &snap, lang);
                }
                notify_this_pc_updated();
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    println!();
    if is_ru {
        println!("Размонтирование виртуальных дисков...");
    } else {
        println!("Unmounting virtual drives...");
    }
    for (_, drive) in mounted {
        let letter = drive.virtual_letter;
        drive.unmount();
        if is_ru {
            println!("  [OK] {letter}: размонтирован");
        } else {
            println!("  [OK] {letter}: unmounted");
        }
    }
    notify_this_pc_updated();
    if is_ru {
        println!("Завершено.");
    } else {
        println!("Finished.");
    }

    ExitCode::SUCCESS
}
