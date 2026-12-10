#![recursion_limit = "512"]

mod apply;
mod browse;
mod config;
mod cam16;
mod dynamic;
mod icc;
mod manifest;
mod modules;
mod normalize;
mod paths;
mod scheme;
mod setup;
#[cfg(windows)]
mod windows;

use anyhow::{Context, Result};
use config::{CoatConfig, Flavour};
use console::style;
use modules::{module_docs, MODULES};
use scheme::{
    color_preview_string, find_scheme, header_string, list_schemes, pick_random_scheme,
    print_color_preview, schemes_clone,
    schemes_exists, schemes_update, Scheme,
};
use std::fs;
use std::time::Duration;

/// A status line shown while work runs, cleared when it is done so a result
/// line can take its place.
///
/// Still, not a spinner: an apply is over in a few milliseconds, before a
/// spinner's first frame, and animating the slow Windows steps took a thread and
/// a progress-bar crate with three dependencies of its own.
pub struct Status(bool);

pub fn status(label: &str) -> Status {
    let term = console::Term::stdout();
    if !term.is_term() {
        return Status(false);
    }
    print!("{} {}", style("…").cyan(), label);
    let _ = term.flush();
    Status(true)
}

impl Status {
    pub fn finish_and_clear(self) {
        if self.0 {
            let _ = console::Term::stdout().clear_line();
        }
    }
}

/// Apply `scheme` to every named app under a single spinner, then clear it. Only
/// failures are printed — successes are left to the caller's one-line summary,
/// so a 20-app apply stays two lines instead of twenty. Under `--dry` each app
/// that would change is listed with a diff instead.
///
/// Returns the apps that applied successfully, and those whose files changed
/// (and so were reloaded).
fn apply_with_spinner(
    apps: &[String],
    scheme: &Scheme,
    config: &CoatConfig,
    opts: apply::Options,
) -> Result<(Vec<String>, Vec<String>)> {
    modules::set_quiet(true);
    let pb = status(&format!(
        "Applying to {} app{}...",
        apps.len(),
        if apps.len() == 1 { "" } else { "s" }
    ));
    let results = apply::apply_all(apps, scheme, config, opts);
    pb.finish_and_clear();
    modules::set_quiet(false);

    let mut applied = Vec::new();
    let mut changed = Vec::new();
    for (app, result) in results {
        match result {
            Ok(outcome) => {
                applied.push(app.clone());
                // Notes are for when one app is being looked at, not a 20-app
                // apply where they would repeat every time.
                if opts.dry || apps.len() == 1 {
                    for note in &outcome.notes {
                        println!("{} {}: {}", style("note").yellow(), app, note);
                    }
                }
                if opts.dry {
                    print_dry(&app, &outcome);
                }
                if outcome.touched {
                    changed.push(app);
                }
            }
            Err(e) => println!("{} {}  {}", style("✗").red(), app, style(format!("{:#}", e)).red()),
        }
    }
    Ok((applied, changed))
}

/// What `--dry` found for one app: each file it would write, with a diff of
/// what would change in a file that exists.
fn print_dry(app: &str, outcome: &apply::Outcome) {
    const MAX_LINES: usize = 40;
    if outcome.changed.is_empty() {
        return;
    }
    println!("{}", style(app).bold());
    for change in &outcome.changed {
        if let Some(src) = &change.copied_from {
            let mark = if change.old.is_some() { style("~").yellow() } else { style("+").green() };
            println!("  {} {}  {}", mark, change.path.display(), style(format!("(copy of {})", src.display())).dim());
            continue;
        }
        let Some(old) = &change.old else {
            println!(
                "  {} {}  {}",
                style("+").green(),
                change.path.display(),
                style(format!("(new, {} lines)", change.new.lines().count())).dim()
            );
            continue;
        };
        println!("  {} {}", style("~").yellow(), change.path.display());
        let lines = apply::diff(old, &change.new, 1);
        for line in lines.iter().take(MAX_LINES) {
            let styled = match line.chars().next() {
                Some('-') => style(line.as_str()).red(),
                Some('+') => style(line.as_str()).green(),
                _ => style(line.as_str()).dim(),
            };
            println!("      {}", styled);
        }
        if lines.len() > MAX_LINES {
            println!("      {}", style(format!("… {} more", lines.len() - MAX_LINES)).dim());
        }
    }
    println!();
}

/// The summary under an apply: how many apps took it, then which of them
/// actually changed -- the only ones that were told to reload.
fn print_applied(applied: usize, total: usize, changed: &[String], opts: apply::Options) {
    if opts.dry {
        if changed.is_empty() {
            println!("Nothing would change.");
        } else {
            println!("Would change {} of {}: {}", changed.len(), total, changed.join(", "));
        }
        return;
    }
    println!(
        "{} scheme to {}/{} application{}!",
        if applied == total { "Applied" } else { "Partially applied" },
        applied,
        total,
        if total == 1 { "" } else { "s" }
    );
    let reloaded = if opts.force { " Reloaded every app (--force)." } else { "" };
    if applied == 0 {
        // Nothing applied, so there is nothing to say about what changed.
    } else if changed.is_empty() {
        let quiet = if opts.force { "Nothing changed." } else { "Nothing changed, nothing reloaded." };
        println!("{}", style(format!("{}{}", quiet, reloaded)).dim());
    } else if changed.len() < applied || opts.force {
        println!("{}", style(format!("Changed: {}.{}", changed.join(", "), reloaded)).dim());
    }
}

/// `CoatConfig::check`'s warnings, on stderr so they never end up in a pipe.
fn print_warnings(warnings: &[String]) {
    for w in warnings {
        eprintln!("{} {}", style("warning:").yellow(), w);
    }
}

/// The module `app` names, or exit listing the ones that exist.
fn require_module(app: &str) -> &'static modules::Module {
    if let Some(m) = modules::find(app) {
        return m;
    }
    eprintln!("Error: No module found for '{}'\n", app);
    eprintln!("Available modules:");
    for m in MODULES {
        eprintln!("  - {}", m.name);
    }
    std::process::exit(1);
}

fn print_usage(prog: &str) {
    println!("coat - color scheme configurator\n");
    println!("Usage: {} [COMMAND] [OPTIONS]\n", prog);
    println!("Commands:");
    println!("  clone               Clone the schemes repository");
    println!("  update              Update the schemes repository");
    println!("  list [OPTIONS]      List available color schemes");
    println!("  browse [OPTIONS]    Scroll through schemes interactively, apply on Enter");
    println!("  search <term>       Search schemes by name or author");
    println!("  set <scheme>        Switch to a scheme and apply everywhere (--base16/--base24)");
    println!("  random [OPTIONS]    Pick a random scheme, preview it, and apply");
    println!("  match [image]       Build a scheme from the current wallpaper, and apply");
    println!("  apply [app]         Apply current scheme to all apps or one specific app");
    println!("                      (only apps whose files changed are reloaded)");
    println!("  watch               Apply again whenever coat.yaml or the scheme changes");
    println!("  setup [app]         Do an app's one-time root step (tty: consoles from boot)");
    println!("  remove <app>        Undo an app's theming and disable its module");
    println!("                      (--dry to preview, --keep-enabled to leave coat.yaml alone)");
    println!("  docs <app>          Show setup instructions for an app");
    println!("  completions <shell> Install shell completions (fish, powershell; --print to stdout)");
    println!("  help                Show this help message");
    println!();
    println!("List/Search/Browse/Random Options:");
    println!("  --dark              Show/pick only dark variant schemes");
    println!("  --light             Show/pick only light variant schemes");
    println!("  --no-preview        Skip color swatches (list/search only)");
    println!("  --dry               Preview a random pick without applying (random only)");
    println!("  --yes, -y           Apply a random pick without prompting (random only)");
    println!();
    println!("Apply Options:");
    println!("  --dry, -n           Show what would change, with a diff; write nothing");
    println!("  --force, -f         Reload every app, even ones whose files did not change");
    if cfg!(windows) {
        println!();
        println!("Set/Browse/Random Options (Windows):");
        println!("  --elevate           Prompt for admin to theme the logon screen");
    }
    println!();
    println!("Examples:");
    println!("  {} set gruvbox       Switch to gruvbox and apply everywhere", prog);
    println!("  {} set nord --base24 Take the Base24 copy of a scheme that has both", prog);
    println!("  {} browse            Scroll schemes interactively and apply one", prog);
    println!("  {} browse --dark     Browse only dark schemes", prog);
    println!("  {} random            Pick a random scheme, preview, then confirm", prog);
    println!("  {} random --dark     Pick a random dark scheme", prog);
    println!("  {} random -y         Pick and apply a random scheme, no prompt", prog);
    println!("  {} random --dry      Preview a random scheme without applying", prog);
    println!("  {} match             Build a scheme from the current wallpaper", prog);
    println!("  {} match --light     Build a light one instead of a dark one", prog);
    println!("  {} match --auto      Let the wallpaper's brightness decide", prog);
    println!("  {} match --slots     Keep base16 slot meanings: red is red, green is green", prog);
    println!("  {} match --dry       Generate and preview it, apply nothing", prog);
    println!("  {} apply             Apply current scheme to all enabled apps", prog);
    println!("  {} apply kitty       Apply current scheme only to kitty", prog);
    println!("  {} apply --dry       Show what an apply would change", prog);
    println!("  {} watch             Re-apply on every save of coat.yaml", prog);
    println!("  {} remove kitty      Undo kitty's theming", prog);
    println!("  {} list --dark       List dark schemes", prog);
}

fn ensure_schemes() -> Result<()> {
    if !schemes_exists() {
        println!("Schemes repository not found. Cloning...");
        schemes_clone()?;
        println!();
    }
    Ok(())
}

fn cmd_apply(args: &[String], _prog: &str) -> Result<()> {
    let specific_app = args.iter().find(|a| !a.starts_with('-')).map(|s| s.as_str());
    let opts = apply::Options {
        force: args.iter().any(|a| a == "--force" || a == "-f"),
        dry: args.iter().any(|a| a == "--dry" || a == "--dry-run" || a == "-n"),
    };

    if let Some(app) = specific_app {
        require_module(app);
    }

    ensure_schemes()?;

    let config = CoatConfig::load().context("Failed to load coat.yaml")?;
    print_warnings(&config.check()?);

    println!("Loading scheme: {}", config.scheme);
    let scheme = find_scheme(&config.scheme, config.prefer_base24.prefers_base24())
        .with_context(|| format!("Failed to load scheme '{}'", config.scheme))?;
    println!("Applying scheme: {}", scheme.name);
    print_warnings(&modules::inert_overrides(&scheme, &config));

    let apps: Vec<String> = match specific_app {
        Some(app) => vec![app.to_string()],
        None => {
            if config.enabled.is_empty() {
                println!("No modules enabled in coat.yaml.");
                return Ok(());
            }
            config.enabled.clone()
        }
    };

    let (applied, changed) = apply_with_spinner(&apps, &scheme, &config, opts)?;

    println!();
    print_applied(applied.len(), apps.len(), &changed, opts);
    if !opts.dry {
        setup::offer(&applied);
    }

    Ok(())
}

/// `coat setup [module]`: a module's one-time root step, now. With no module,
/// list the ones that have one and whether it is in place.
fn cmd_setup(args: &[String]) -> Result<()> {
    let home = paths::home_dir().context("Cannot determine home directory")?;
    let Some(app) = args.iter().find(|a| !a.starts_with('-')) else {
        println!("Modules with a one-time setup step:\n");
        for m in MODULES {
            let Some(s) = m.setup else { continue };
            let state = if (s.installed)(&home) {
                style("set up".to_string()).green()
            } else if let Some(why) = (s.unavailable)() {
                style(format!("unavailable: {}", why)).dim()
            } else {
                style("not set up".to_string()).yellow()
            };
            println!("  {:<6} {}\n         {}", m.name, state, s.what);
        }
        return Ok(());
    };
    let module = require_module(app);
    let Some(setup) = module.setup else {
        println!("{} has no setup step: `coat apply {}` does everything.", module.name, module.name);
        return Ok(());
    };
    if (setup.installed)(&home) && !args.iter().any(|a| a == "--force" || a == "-f") {
        println!("{} is already set up. --force does it again.", module.name);
        return Ok(());
    }
    println!("{}: {}", module.name, setup.what);
    setup::run(module.name, setup, &home)?;
    println!("{} {} set up.", style("✓").green(), module.name);
    Ok(())
}

/// `coat watch`: apply again whenever coat.yaml, the current scheme, or the
/// matched wallpaper scheme changes on disk.
///
/// Because an apply only writes -- and only reloads -- what changed, saving an
/// edit to `overrides.kitty.opacity` repaints kitty a moment later and touches
/// nothing else. Polls mtimes rather than using inotify: three stat calls a
/// third of a second apart cost nothing, need no dependency, and work the same
/// on Windows.
fn cmd_watch() -> Result<()> {
    ensure_schemes()?;
    let paths = [CoatConfig::path()?, config::state_path()?, dynamic::match_path()?];
    let stamp = || -> Vec<Option<std::time::SystemTime>> {
        paths.iter().map(|p| fs::metadata(p).and_then(|m| m.modified()).ok()).collect()
    };

    println!("Watching {} — Ctrl-C to stop.", paths[0].display());
    modules::set_quiet(true);
    let mut last = stamp();
    loop {
        std::thread::sleep(Duration::from_millis(300));
        if stamp() == last {
            continue;
        }
        // An editor's save can be more than one write (truncate, then fill; or
        // a temp file renamed over). Let it settle before reading.
        std::thread::sleep(Duration::from_millis(100));
        last = stamp();
        if let Err(e) = watch_apply() {
            println!("{} {:#}", style("✗").red(), e);
        }
    }
}

/// One `coat watch` round: the whole config again, since any of it may have
/// changed, and a line saying what that did.
fn watch_apply() -> Result<()> {
    let config = CoatConfig::load().context("Failed to load coat.yaml")?;
    normalize::init(config.normalize.clone());
    print_warnings(&config.check()?);
    let scheme = find_scheme(&config.scheme, config.prefer_base24.prefers_base24())
        .with_context(|| format!("Failed to load scheme '{}'", config.scheme))?;
    print_warnings(&modules::inert_overrides(&scheme, &config));

    let mut changed = Vec::new();
    for (app, result) in apply::apply_all(&config.enabled, &scheme, &config, apply::Options::default()) {
        match result {
            Ok(o) if o.touched => changed.push(app),
            Ok(_) => {}
            Err(e) => println!("{} {}  {}", style("✗").red(), app, style(format!("{:#}", e)).red()),
        }
    }
    if changed.is_empty() {
        println!("{}", style(format!("{}: nothing changed", scheme.name)).dim());
    } else {
        println!("{}: changed {}", scheme.name, changed.join(", "));
    }
    Ok(())
}

/// Whether coat.yaml's enabled list mentions this app, by any of its names.
fn module_is_enabled(app: &str) -> Result<bool> {
    let module = modules::find(app).map(|m| m.name);
    Ok(CoatConfig::load()
        .map(|c| c.enabled.iter().any(|m| m == app || modules::find(m).map(|f| f.name) == module))
        .unwrap_or(false))
}

/// Drop `  - <app>` from the enabled list in coat.yaml, leaving every comment
/// and every other key exactly as it was. Any of the module's names counts, so
/// `coat remove vesktop` also takes out a `- discord`. Returns whether a line
/// was removed.
fn disable_module_in_config(app: &str) -> Result<bool> {
    let path = CoatConfig::path()?;
    if !path.exists() {
        return Ok(false);
    }
    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;

    let module = modules::find(app).map(|m| m.name);
    let mut removed = false;
    let kept: Vec<&str> = content
        .lines()
        .filter(|line| {
            let t = line.trim();
            let Some(item) = t.strip_prefix("- ") else {
                return true;
            };
            // Only inside a list, and only an exact name — `- fish` must never
            // take out `- fishy` or a `scheme: fish` line.
            let item = item.trim();
            if item == app || (module.is_some() && modules::find(item).map(|m| m.name) == module) {
                removed = true;
                return false;
            }
            true
        })
        .collect();

    if removed {
        let mut out = kept.join("\n");
        if content.ends_with('\n') {
            out.push('\n');
        }
        fs::write(&path, out)
            .with_context(|| format!("Failed to write {}", path.display()))?;
    }
    Ok(removed)
}


/// Did the user pass `--elevate`? Windows-only; ignored elsewhere.
fn wants_elevation(args: &[String]) -> bool {
    args.iter().any(|a| a == "--elevate")
}

/// Persist `scheme` as the current scheme and apply it everywhere.
/// Shared by `set`, `random`, and `browse`.
///
/// `elevate` only means anything on Windows, where it authorizes a UAC prompt
/// for the logon-screen and HKLM registry keys.
fn set_and_apply(scheme: &Scheme, elevate: bool) -> Result<()> {
    // Load *before* the rewrite. Only fonts, opacity and the enabled list are
    // read from here — the scheme itself arrives as an argument — so this is
    // the same config we'd get afterwards, and a coat.yaml that doesn't parse
    // now stops us before the file has been touched. Loading afterwards meant
    // a bad config left coat.yaml naming a scheme that was never applied.
    let config = CoatConfig::load().context("Failed to load coat.yaml")?;
    print_warnings(&config.check()?);
    print_warnings(&modules::inert_overrides(scheme, &config));

    // Remembered in the state file, never written back into coat.yaml. See
    // config::state_path.
    config::save_state(&scheme.slug, scheme.is_base24)?;
    println!();

    // Platform-specific theming
    #[cfg(windows)]
    {
        windows::apply_all(&config.paint(scheme)?, &config, elevate)?;
    }

    #[cfg(not(windows))]
    {
        let _ = elevate; // Windows-only flag
        if config.enabled.is_empty() {
            println!("No modules enabled. Add apps to coat.yaml and run 'coat apply'.");
        } else {
            let opts = apply::Options::default();
            let (applied, changed) = apply_with_spinner(&config.enabled, scheme, &config, opts)?;
            print_applied(applied.len(), config.enabled.len(), &changed, opts);
            setup::offer(&applied);
        }
    }

    Ok(())
}

/// `coat remove <app> [--dry] [--keep-enabled]`
///
/// The inverse of `coat apply <app>`, driven off the manifest the apply wrote.
fn cmd_remove(args: &[String]) -> Result<()> {
    let Some(app) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("Error: remove requires an app name\n");
        eprintln!("Usage: coat remove <app> [--dry] [--keep-enabled]");
        eprintln!("\nApplied modules coat can remove:");
        let m = manifest::load();
        if m.modules.is_empty() {
            eprintln!("  (none recorded yet — they are recorded on apply)");
        } else {
            for name in m.modules.keys() {
                eprintln!("  {}", name);
            }
        }
        std::process::exit(1);
    };
    let dry = args.iter().any(|a| a == "--dry" || a == "--dry-run");
    let keep_enabled = args.iter().any(|a| a == "--keep-enabled");

    let done = modules::remove_module(app, dry)?;

    if done.is_empty() {
        println!("Nothing left to undo for {}.", app);
    } else {
        println!("{} {}:\n", if dry { "Would clean up" } else { "Cleaned up" }, app);
        for line in &done {
            println!("  {}", line);
        }
        println!();
    }

    if keep_enabled {
        println!("Left enabled in coat.yaml — the next apply will write it again.");
    } else if dry {
        if module_is_enabled(app)? {
            println!("Would also drop '{}' from the enabled list in coat.yaml.", app);
        }
    } else if disable_module_in_config(app)? {
        println!("Disabled '{}' in coat.yaml.", app);
    }
    Ok(())
}

/// `coat match [image] [--light|--auto] [--slots] [--dry]`
fn cmd_match(args: &[String]) -> Result<()> {
    use dynamic::Polarity;

    // Dark unless told otherwise. Inferring polarity from the image was the
    // default once and it was wrong: a snowy wallpaper turned the desktop white.
    let polarity = if args.iter().any(|a| a == "--light") {
        Polarity::Light
    } else if args.iter().any(|a| a == "--auto") {
        Polarity::Auto
    } else {
        Polarity::Dark
    };
    let dry = args.iter().any(|a| a == "--dry" || a == "--dry-run");
    // Raw is the default: the image's colours as they are. --slots opts into the
    // semantic palette, where every accent holds the colour its name promises.
    let raw = !args.iter().any(|a| a == "--slots");

    let image = match args.iter().find(|a| !a.starts_with('-')) {
        Some(p) => std::path::PathBuf::from(p),
        None => dynamic::current_wallpaper()?,
    };
    if !image.is_file() {
        eprintln!("No such image: {}", image.display());
        std::process::exit(1);
    }

    println!("Sampling: {}\n", image.display());
    let (scheme, yaml) = dynamic::scheme_from_image(&image, polarity, raw)?;

    println!("{}", scheme::header_string(&scheme));
    scheme::print_color_preview(&scheme);
    println!();

    if dry {
        println!("Preview only — nothing written or applied.");
        return Ok(());
    }

    dynamic::save_match(&yaml)?;
    set_and_apply(&scheme, wants_elevation(args))
}

fn cmd_set(args: &[String]) -> Result<()> {
    // First non-flag argument, so `coat set --elevate gruvbox` works too.
    let Some(name) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("Error: set requires a scheme name\n");
        eprintln!("Usage: coat set <scheme> [--base16|--base24] [--elevate]");
        std::process::exit(1);
    };

    ensure_schemes()?;

    // --base24/--base16 pick the family for this call. ~46 slugs exist in both,
    // and without a flag the only way to reach the other one was to edit
    // prefer_base24 in coat.yaml first and hope nothing read it in between --
    // which is exactly what the theme picker used to do.
    let prefer_base24 = if args.iter().any(|a| a == "--base24") {
        true
    } else if args.iter().any(|a| a == "--base16") {
        false
    } else if CoatConfig::load_file().map(|c| c.prefer_base24).ok() == Some(Flavour::Any) {
        // `any`: take the base24 copy when a theme has both -- it's a superset
        // of the base16 one -- and fall back to base16 when that's all there is.
        true
    } else {
        CoatConfig::load().map(|c| c.prefer_base24.prefers_base24()).unwrap_or(false)
    };
    let scheme = match find_scheme(name, prefer_base24) {
        Ok(s) => s,
        Err(_) => {
            eprintln!("Scheme '{}' not found.", name);
            let suggestions = scheme::suggest_schemes(name, 5);
            if !suggestions.is_empty() {
                eprintln!("\nDid you mean:");
                for s in &suggestions {
                    eprintln!("  {}", s);
                }
            } else {
                eprintln!("\nRun 'coat browse' or 'coat list' to see available schemes.");
            }
            std::process::exit(1);
        }
    };

    println!("Setting scheme: {}\n", scheme.name);

    set_and_apply(&scheme, wants_elevation(args))
}

fn cmd_random(args: &[String]) -> Result<()> {
    // Optional variant filter, mirroring list/search flags.
    let variant_filter = args.iter().find_map(|a| match a.as_str() {
        "--dark"  => Some("dark"),
        "--light" => Some("light"),
        _         => None,
    });
    // --dry previews the pick without persisting or applying it.
    let dry = args.iter().any(|a| a == "--dry" || a == "--dry-run");
    // --yes / -y skips the confirmation prompt and applies immediately.
    let auto = args.iter().any(|a| a == "--yes" || a == "-y");
    let elevate = wants_elevation(args);

    ensure_schemes()?;

    // The setting itself, not the flavour of whatever is applied right now.
    let flavour = CoatConfig::load_file().map(|c| c.prefer_base24).unwrap_or_default();

    let pick = || pick_random_scheme(variant_filter, flavour)
        .context("Failed to pick a random scheme");

    let term = console::Term::stdout();
    if dry || auto || !term.is_term() {
        let scheme = pick()?;
        println!("🎲 Randomly selected: {} by {}", scheme.name, scheme.author);
        if !scheme.variant.is_empty() {
            println!("   Variant: {}", scheme.variant);
        }
        print_color_preview(&scheme);
        println!();
        if dry {
            println!("(preview only — not applied)");
            return Ok(());
        }
        return set_and_apply(&scheme, elevate);
    }

    // Interactive: redraw in place, keep a history so you can step back.
    use console::Key;
    let mut history = vec![pick()?];
    let mut idx = 0;
    term.hide_cursor().ok();
    let outcome = (|| -> Result<Option<usize>> {
        loop {
            let scheme = &history[idx];
            let badge = variant_filter.map(|v| format!("  [{}]", v)).unwrap_or_default();
            let mut frame = format!(
                "\x1b[1mcoat random\x1b[0m  {}/{}{}\n\n",
                idx + 1,
                history.len(),
                badge
            );
            frame.push_str(&header_string(scheme));
            frame.push_str(&color_preview_string(scheme));
            frame.push_str(
                "\n\x1b[2mr/space/→ reroll · ←/b back · Enter apply · q quit\x1b[0m\n",
            );
            term.move_cursor_to(0, 0)?;
            term.clear_to_end_of_screen()?;
            print!("{}", frame);
            term.flush()?;

            match term.read_key()? {
                Key::Char('r') | Key::Char(' ') | Key::ArrowRight | Key::Char('l') | Key::Char('j') | Key::ArrowDown => {
                    if idx + 1 < history.len() {
                        idx += 1;
                    } else {
                        history.push(pick()?);
                        idx = history.len() - 1;
                    }
                }
                Key::ArrowLeft | Key::Char('b') | Key::Char('h') | Key::Char('k') | Key::ArrowUp => {
                    idx = idx.saturating_sub(1);
                }
                Key::Enter | Key::Char('y') => return Ok(Some(idx)),
                Key::Char('q') | Key::Char('n') | Key::Escape => return Ok(None),
                _ => {}
            }
        }
    })();
    term.show_cursor().ok();
    term.clear_screen().ok();

    match outcome? {
        Some(i) => set_and_apply(&history[i], elevate),
        None => { println!("Not applied."); Ok(()) }
    }
}

fn cmd_browse(args: &[String]) -> Result<()> {
    let variant_filter = args.iter().find_map(|a| match a.as_str() {
        "--dark"  => Some("dark"),
        "--light" => Some("light"),
        _         => None,
    });

    ensure_schemes()?;

    match browse::browse(variant_filter)? {
        Some(scheme) => {
            println!("Setting scheme: {}\n", scheme.name);
            set_and_apply(&scheme, wants_elevation(args))
        }
        None => {
            println!("No scheme selected.");
            Ok(())
        }
    }
}

fn cmd_list(args: &[String]) -> Result<()> {
    ensure_schemes()?;
    let mut variant_filter = None;
    let mut show_preview = true;
    for arg in args {
        match arg.as_str() {
            "--dark"       => variant_filter = Some("dark"),
            "--light"      => variant_filter = Some("light"),
            "--no-preview" => show_preview = false,
            _              => {}
        }
    }
    list_schemes(variant_filter, None, show_preview)
}

fn cmd_search(args: &[String]) -> Result<()> {
    if args.is_empty() {
        eprintln!("Error: search requires a search term\n");
        eprintln!("Usage: coat search <term>");
        std::process::exit(1);
    }
    ensure_schemes()?;
    let term = &args[0];
    let mut variant_filter = None;
    let mut show_preview = true;
    for arg in &args[1..] {
        match arg.as_str() {
            "--dark"       => variant_filter = Some("dark"),
            "--light"      => variant_filter = Some("light"),
            "--no-preview" => show_preview = false,
            _              => {}
        }
    }
    list_schemes(variant_filter, Some(term), show_preview)
}

/// The completion script, kept as a static file so packagers can install it
/// too; embedded here so `coat completions` works from a bare `cargo install`.
const FISH_COMPLETIONS: &str = include_str!("../completions/coat.fish");
const PS_COMPLETIONS: &str = include_str!("../completions/coat.ps1");

/// Ask PowerShell where `$PROFILE` lives. Worth spawning a process for:
/// the path differs between Windows PowerShell 5.1 (`Documents\WindowsPowerShell`)
/// and PowerShell 7 (`Documents\PowerShell`), and Documents itself is often
/// redirected into OneDrive — guessing gets it wrong on most real machines.
/// Prefers `pwsh` and falls back to the in-box `powershell`.
fn powershell_profile_path() -> Result<std::path::PathBuf> {
    for exe in ["pwsh", "powershell"] {
        let out = std::process::Command::new(exe)
            .args(["-NoProfile", "-NonInteractive", "-Command", "$PROFILE"])
            .output();
        if let Ok(out) = out {
            if out.status.success() {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !path.is_empty() {
                    return Ok(std::path::PathBuf::from(path));
                }
            }
        }
    }
    anyhow::bail!("Could not locate $PROFILE — is PowerShell on PATH?")
}

/// Write the completion script beside `$PROFILE` and dot-source it from there.
/// PowerShell has no autoloaded completions directory, so the profile line is
/// what actually makes them live. Both steps are idempotent.
fn install_powershell_completions() -> Result<()> {
    let profile = powershell_profile_path()?;
    let dir = profile
        .parent()
        .context("$PROFILE has no parent directory")?
        .to_path_buf();
    fs::create_dir_all(&dir)
        .with_context(|| format!("Failed to create {}", dir.display()))?;

    let script = dir.join("coat.completion.ps1");
    fs::write(&script, PS_COMPLETIONS)
        .with_context(|| format!("Failed to write {}", script.display()))?;
    println!("Installed PowerShell completions → {}", script.display());

    // Match on the filename, not the full line, so a profile edited by hand
    // (different quoting, absolute vs. $PSScriptRoot) isn't duplicated.
    let existing = fs::read_to_string(&profile).unwrap_or_default();
    if existing.contains("coat.completion.ps1") {
        println!("$PROFILE already sources it — nothing to add.");
    } else {
        let mut updated = existing;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(&format!(
            "\n# coat completions\n. '{}'\n",
            script.display()
        ));
        fs::write(&profile, updated)
            .with_context(|| format!("Failed to write {}", profile.display()))?;
        println!("Added a source line to {}", profile.display());
    }

    println!("Start a new shell (or run '. $PROFILE') to pick them up.");
    Ok(())
}

fn cmd_completions(args: &[String]) -> Result<()> {
    // `--print`/`--stdout` emits the script instead of installing it, for
    // packagers or anyone routing it elsewhere.
    let print_only = args.iter().any(|a| a == "--print" || a == "--stdout");
    let shell = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(|s| s.as_str());

    match shell {
        Some("fish") => {
            if print_only {
                print!("{}", FISH_COMPLETIONS);
                return Ok(());
            }
            let dir = crate::paths::config_dir()
                .context("Cannot determine config directory")?
                .join("fish/completions");
            fs::create_dir_all(&dir)
                .with_context(|| format!("Failed to create {}", dir.display()))?;
            let path = dir.join("coat.fish");
            fs::write(&path, FISH_COMPLETIONS)
                .with_context(|| format!("Failed to write {}", path.display()))?;
            println!("Installed fish completions → {}", path.display());
            println!("Start a new shell (or run 'exec fish') to pick them up.");
            Ok(())
        }
        Some("powershell") | Some("pwsh") => {
            if print_only {
                print!("{}", PS_COMPLETIONS);
                return Ok(());
            }
            install_powershell_completions()
        }
        Some(other) => {
            eprintln!("Unsupported shell: {}\n", other);
            eprintln!("Supported shells: fish, powershell");
            std::process::exit(1);
        }
        None => {
            eprintln!("Usage: coat completions <shell> [--print]\n");
            eprintln!("Supported shells: fish, powershell");
            std::process::exit(1);
        }
    }
}

/// Hidden helper used by shell completions to enumerate dynamic candidates.
/// Deliberately silent and side-effect free — never clones the library.
fn cmd_complete(args: &[String]) -> Result<()> {
    match args.first().map(|s| s.as_str()) {
        Some("schemes") => {
            if schemes_exists() {
                for slug in scheme::all_slugs().unwrap_or_default() {
                    println!("{}", slug);
                }
            }
        }
        Some("modules") => {
            for m in MODULES {
                println!("{}", m.name);
            }
        }
        // `alias<TAB>module`: fish reads the tab as "candidate, description".
        Some("aliases") => {
            for m in MODULES {
                for alias in m.aliases {
                    println!("{}\t{}", alias, m.name);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn cmd_docs(args: &[String], prog: &str) -> Result<()> {
    let Some(app) = args.first() else {
        eprintln!("Error: docs requires an app name\n");
        eprintln!("Usage: {} docs <app>", prog);
        eprintln!("\nAvailable modules:");
        for m in MODULES {
            eprintln!("  - {}", m.name);
        }
        std::process::exit(1);
    };
    module_docs(require_module(app).name);
    Ok(())
}

fn main() {
    // Rust ignores SIGPIPE, so `coat list | head` made every later println!
    // panic with "Broken pipe" once head had exited. The default action ends
    // the process quietly instead, as it does for every other CLI.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    let args: Vec<String> = std::env::args().collect();
    let prog = args[0].as_str();

    // Must run before any scheme is loaded — `Scheme::load_file` consults this.
    // A missing or unparseable config simply leaves normalization off.
    if let Ok(cfg) = CoatConfig::load() {
        normalize::init(cfg.normalize.clone());
    }

    let result = if args.len() < 2 {
        // No command: show config summary
        cmd_info()
    } else {
        match args[1].as_str() {
            "clone"           => schemes_clone(),
            "update"          => schemes_update(),
            "list"            => cmd_list(&args[2..]),
            "search"          => cmd_search(&args[2..]),
            "set"             => cmd_set(&args[2..]),
            // `dynamic` is an alias: it is what this reads as in conversation.
            "match" | "dynamic" => cmd_match(&args[2..]),
            "random"          => cmd_random(&args[2..]),
            "browse"          => cmd_browse(&args[2..]),
            "apply"           => cmd_apply(&args[2..], prog),
            "watch"           => cmd_watch(),
            "setup"           => cmd_setup(&args[2..]),
            "remove" | "rm"   => cmd_remove(&args[2..]),
            "docs"            => cmd_docs(&args[2..], prog),
            "completions"     => cmd_completions(&args[2..]),
            "__complete"      => cmd_complete(&args[2..]),
            // Hidden: the UAC-elevated child spawned by `--elevate`.
            #[cfg(windows)]
            "__winelevate"    => windows::cmd_elevated_keys(&args[2..]),
            "help" | "--help" => { print_usage(prog); Ok(()) }
            other             => {
                eprintln!("Unknown command: {}\n", other);
                print_usage(prog);
                std::process::exit(1);
            }
        }
    };

    if let Err(e) = result {
        eprintln!("Error: {:#}", e);
        std::process::exit(1);
    }
}

fn cmd_info() -> Result<()> {
    println!("coat - color scheme configurator\n");

    let config = match CoatConfig::load() {
        Ok(c) => c,
        Err(e) => {
            println!("No config found at ~/.config/coat/coat.yaml");
            println!("Error: {}\n", e);
            println!("Run 'coat help' to get started.");
            return Ok(());
        }
    };

    println!("Scheme: {}", config.scheme);
    println!("Enabled ({}):", config.enabled.len());
    for app in &config.enabled {
        println!("  - {}", app);
    }
    println!();
    if !config.font_monospace().is_empty() {
        println!("Font (monospace): {} {}pt", config.font_monospace(), config.font_size_terminal());
    }
    if !config.font_sansserif().is_empty() {
        println!("Font (sans-serif): {}", config.font_sansserif());
    }

    if schemes_exists() {
        println!("\nScheme library: installed");
        if !config.scheme.is_empty() {
            match find_scheme(&config.scheme, config.prefer_base24.prefers_base24()) {
                Ok(scheme) => {
                    println!("\nCurrent scheme: {} by {}", scheme.name, scheme.author);
                    if !scheme.variant.is_empty() {
                        println!("Variant: {}", scheme.variant);
                    }
                }
                Err(e) => println!("\nFailed to load scheme '{}': {}", config.scheme, e),
            }
        }
    } else {
        println!("\nScheme library: not installed — run 'coat clone'");
    }

    Ok(())
}
