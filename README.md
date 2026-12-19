# smart-tbw-drives

Легковесная утилита для **Windows 10 / 11**, написанная на **Rust**, которая добавляет в Проводник Windows (**«Этот компьютер» → «Устройства и диски»**) виртуальные диски-дубликаты в режиме **только чтение** для наглядного отображения оставшегося ресурса перезаписи (**TBW / S.M.A.R.T.**) ваших реальных накопителей.

Работает напрямую через **WinFsp 2.1** (динамический загрузчик DLL без `bindgen`/`libclang`) и `smartctl` (`--json`), обновляет данные каждые 5 минут и практически не расходует ресурсы CPU/RAM.

---

## Возможности

- **Виртуальные диски в Проводнике (Read-Only):** создаёт безопасные тома «только чтение» (`STATUS_MEDIA_WRITE_PROTECTED` на любую попытку записи, удаления или переименования).
- **Наглядная метка и шкала заполнения:**
  - Имя тома: `TBW C: (83%) | 54°C` (подставляется буква/имя диска, остаток ресурса в процентах и температура).
  - Шкала `1 ТБ` виртуального диска (`1024^4` байт) = `1 ТБ` паспортного ресурса `TBW`, поэтому Проводник показывает настоящие единицы **ТБ** (например, *«181 ТБ свободно из 220 ТБ»*).
- **Автогенерируемый отчёт `smart_report.txt`:** внутри каждого виртуального диска лежит файл в кодировке UTF-8 (BOM + CRLF) с моделью, серийником, прошивкой, записанными/оставшимися ТБ, температурой, часами наработки, числом включений, резервными блоками и ошибками.
- **Двуязычность (RU / EN):** автоматическое определение языка по локали Windows или ручной выбор через `"language": "ru" | "en"` в `config.json` (либо флаг `--lang ru|en`).
- **Гибкое чтение S.M.A.R.T.:** поддерживает NVMe (`data_units_written`, `percentage_used`), ATA Device Statistics и популярные ATA-атрибуты (#241/#246/#233/#231/#177/#169/#202/#194/#190/#9/#12/#5/#197), а также автоперебор USB-мостов (`sat`, `sat,12`, `sntjmicron`, `sntrealtek`, `sntasmedia`, `nvme`).
- **Два режима запуска:** обычный (`run.bat`) и системный (`run_as_system.bat` / `stop_system.bat`) для чтения S.M.A.R.T. внешних USB-накопителей с сохранением видимости дисков в Проводнике.

---

## Требования

- **ОС:** Windows 10 (64-bit) или Windows 11
- **[WinFsp](https://winfsp.dev/rel/)** — драйвер пользовательских файловых систем
- **[smartmontools (`smartctl`)](https://github.com/smartmontools/smartmontools/releases)** — утилита чтения S.M.A.R.T.

Быстрая установка зависимостей через `winget` (в терминале от имени администратора):
```powershell
winget install WinFsp.WinFsp
winget install smartmontools.smartmontools
```

---

## Настройка `config.json`

Скопируйте [config.example.json](config.example.json) в `config.json` (файл `config.json` добавлен в `.gitignore`, чтобы случайно не опубликовать серийные номера ваших дисков):

```json
{
  "language": null,
  "refresh_interval_secs": 300,
  "smartctl_path": null,
  "scale_tb_per_tb": 1.0,
  "auto_drive_letters": ["X", "Y", "Z", "W", "V", "U", "T", "S"],
  "percent_source": "auto",
  "only_configured_drives": false,
  "drives": [
    {
      "drive_letter": "C",
      "virtual_letter": "X",
      "rated_tbw_tb": 600.0,
      "enabled": true
    },
    {
      "drive_letter": "D",
      "virtual_letter": "Y",
      "rated_tbw_tb": 300.0,
      "enabled": true
    },
    {
      "drive_letter": "E",
      "virtual_letter": "Z",
      "rated_tbw_tb": null,
      "enabled": false
    }
  ]
}
```

### Основные параметры
- `language`: `"ru"`, `"en"` или `null` (автоопределение по языку интерфейса Windows).
- `refresh_interval_secs`: интервал автообновления в секундах (по умолчанию `300` = 5 минут).
- `smartctl_path`: путь к `smartctl.exe`, если он установлен в нестандартную папку (`null` = автопоиск).
- `scale_tb_per_tb`: масштаб шкалы (`1.0` означает `1 TiB` виртуального тома = `1 TB` ресурса TBW).
- `percent_source`: источник процента в метке тома: `"auto"`, `"tbw"` или `"smart"`.
- `only_configured_drives`: если `true`, монтируются только диски, перечисленные в `drives`.
- Поля каждого диска в `drives`:
  - `drive_letter` / `physical_drive` / `serial` / `model_contains` — сопоставление (приоритет: серийник → буква → номер `PD` → часть модели).
  - `virtual_letter` — желаемая буква виртуального диска (если занята, будет выбрана следующая свободная из `auto_drive_letters`).
  - `rated_tbw_tb` — паспортный TBW в ТБ.
  - `smartctl_type` — принудительный тип моста (например, `"sat"` для USB-боксов).
  - `written_unit_bytes` — ручной множитель для нестандартного ATA-атрибута #241/#242 (например, `1073741824`, если SSD отдаёт запись в GiB).
  - `enabled` — `true` / `false`.

---

## Запуск и управление

> **Важно про Windows и права администратора:**
> Если запустить WinFsp-приложение напрямую «От имени администратора» (UAC), Windows создаст буквы дисков в изолированной сессии администратора — **Проводник их не увидит**. Используйте один из двух правильных режимов ниже.

### Вариант A: Обычный запуск — [run.bat](run.bat)
- Запускается **без прав администратора**.
- Виртуальные диски сразу появляются в Проводнике («Этот компьютер»).
- Команды в окне консоли:
  - `r` + Enter — обновить данные S.M.A.R.T. прямо сейчас
  - `s` + Enter — показать текущую сводку
  - `q` + Enter (или `Ctrl+C`) — корректно размонтировать все виртуальные диски и выйти

### Вариант B: Полный режим (`SYSTEM`) — [run_as_system.bat](run_as_system.bat)
- Запускает утилиту через Планировщик заданий от имени `NT AUTHORITY\SYSTEM`.
- Диски видны в Проводнике во всех сессиях **и** `smartctl` получает доступ к S.M.A.R.T. внешних USB-накопителей.
- Для остановки, размонтирования и удаления задачи запустите [stop_system.bat](stop_system.bat).

### Диагностика и флаги командной строки
Запустите [check.bat](check.bat) или используйте флаги напрямую:
```powershell
.\smart-tbw-drives.exe --config config.json --check
.\smart-tbw-drives.exe --config config.json --once --lang en
.\smart-tbw-drives.exe --stop
```

---

## Сборка из исходников

### Зависимости для сборки
- [Rust](https://rustup.rs/) (`stable-x86_64-pc-windows-msvc`)
- Visual Studio Build Tools (C++ workload + Windows SDK)
- *Никаких `libclang`/`bindgen` или WinFsp Developer SDK не требуется.*

```powershell
# Запуск тестов
cargo test

# Сборка релизного бинарника
cargo build --release
```

Готовый файл: `target\release\smart-tbw-drives.exe`.

---

## English Summary

**smart-tbw-drives** is a lightweight native Windows utility written in **Rust** that mounts your SSD/HDD **TBW (Total Bytes Written)** endurance and **S.M.A.R.T.** health as **read-only virtual drives** right inside File Explorer (*This PC → Devices and drives*) via **WinFsp**.

- **Zero build-time SDK/clang pain:** dynamically loads `winfsp-x64.dll` via Win32 `LoadLibraryW` / `GetProcAddress` using the exact WinFsp 2.1 ABI.
- **Native Explorer TBW bars:** scales `1 TiB` (`1024^4` bytes) = `1 TB` of rated TBW so File Explorer displays true **TB** units (e.g., *181 TB free of 220 TB*).
- **Clean live volume labels:** e.g. `TBW C: (83%) | 54°C` (auto-refreshed every 5 minutes or on demand with `r`).
- **Auto-generated `smart_report.txt`:** UTF-8 (BOM + CRLF) summary inside every virtual drive containing model, serial, firmware, written/remaining TB, temperature, power-on hours, power cycles, spare blocks, and error counters.
- **Read-only by design:** rejects all writes, deletes, renames, and label changes with `STATUS_MEDIA_WRITE_PROTECTED`.
- **Bilingual (RU / EN):** auto-detects Windows UI language, or override with `"language": "en" | "ru"` in `config.json` / `--lang en|ru`.

### Requirements
- Windows 10 / 11 (x64)
- **WinFsp**: `winget install WinFsp.WinFsp` (or https://winfsp.dev/rel/)
- **smartmontools**: `winget install smartmontools.smartmontools` (or https://github.com/smartmontools/smartmontools/releases)

### Quick Start
1. Copy [config.example.json](config.example.json) to `config.json` and set your drives' `rated_tbw_tb` and desired `virtual_letter` values (disable HDDs/external drives without TBW with `"enabled": false`).
2. Run **[run.bat](run.bat)** (standard user mode — immediately visible in File Explorer).
   - *Note:* running directly as elevated Administrator hides WinFsp drive letters from Explorer due to Windows UAC session isolation. If an external USB drive returns `Error=5` (Access Denied) from `smartctl`, use **[run_as_system.bat](run_as_system.bat)** (runs under `NT AUTHORITY\SYSTEM`) and stop with **[stop_system.bat](stop_system.bat)**.
3. Interactive console commands: `r` (refresh now), `s` (status), `q` or `Ctrl+C` (clean unmount & exit).
4. Diagnostics: `check.bat` or `smart-tbw-drives.exe --check --lang en`.

### Build from Source
```powershell
cargo test
cargo build --release
```

---

## Лицензия / License

Проект распространяется под лицензией [MIT](LICENSE).
