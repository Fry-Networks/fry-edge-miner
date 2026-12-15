//! Windows Firewall rule management for partner binaries (v0.4.8).
//!
//! Squirrel-updated partner apps (OlostepBrowser) change their install path on
//! every self-update (`app-X.Y.Z`), so Windows re-prompts the firewall dialog
//! at every launch. FEM pre-creates allow rules for the exact binary path at
//! integration start, refreshing them when the path changes.
use crate::supervisor::platform::BoundedOutput;

use std::path::Path;

use anyhow::Result;
#[cfg(windows)]
use tracing::{info, warn};

pub const OLOSTEP_RULE_NAME: &str = "FEM-OlostepBrowser";

/// Parse the `Program:` line out of `netsh advfirewall firewall show rule
/// name=<n> verbose` output. Returns the bound program path, lowercased.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_rule_program(netsh_output: &str) -> Option<String> {
    netsh_output.lines().find_map(|l| {
        let t = l.trim();
        t.strip_prefix("Program:")
            .map(|v| v.trim().to_lowercase())
            .filter(|v| !v.is_empty())
    })
}

/// The netsh commands (argv form) that reconcile the rule set for `program`:
/// delete any stale rules of this name, then add inbound + outbound allow
/// rules bound to the exact binary path. Pure — unit tested.
pub(crate) fn reconcile_commands(rule_name: &str, program: &str) -> Vec<Vec<String>> {
    let name_arg = format!("name={rule_name}");
    let prog_arg = format!("program={program}");
    vec![
        vec![
            "advfirewall".into(),
            "firewall".into(),
            "delete".into(),
            "rule".into(),
            name_arg.clone(),
        ],
        vec![
            "advfirewall".into(),
            "firewall".into(),
            "add".into(),
            "rule".into(),
            name_arg.clone(),
            "dir=in".into(),
            "action=allow".into(),
            prog_arg.clone(),
            "enable=yes".into(),
            "profile=any".into(),
        ],
        vec![
            "advfirewall".into(),
            "firewall".into(),
            "add".into(),
            "rule".into(),
            name_arg,
            "dir=out".into(),
            "action=allow".into(),
            prog_arg,
            "enable=yes".into(),
            "profile=any".into(),
        ],
    ]
}

/// Program currently bound to `rule_name`, if the rule exists (unelevated —
/// `show rule` needs no admin). `pub(crate)` so callers outside this module
/// (v0.4.29 canary fix: `security_setup::run_hardening_elevated`) can verify
/// a rule genuinely landed rather than trusting an elevated script's exit
/// code alone.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn current_rule_program(rule_name: &str) -> Option<String> {
    let out = crate::supervisor::platform::command("netsh")
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            &format!("name={rule_name}"),
            "verbose",
        ])
        .output_bounded(crate::supervisor::platform::PROBE_TIMEOUT)
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_rule_program(&String::from_utf8_lossy(&out.stdout))
}

/// All 5 single-quote delimiters recognized by Windows PowerShell 5.1 & 7
/// (`System.Management.Automation.Language.SpecialCharacters.IsSingleQuote`):
/// ASCII `'` (U+0027) plus Unicode `‘` (U+2018), `’` (U+2019), `‚` (U+201A),
/// and `‛` (U+201B). Every one is a valid Windows NTFS path character and
/// terminates a single-quoted PowerShell string unless doubled.
#[cfg_attr(not(windows), allow(dead_code))]
const PS_SINGLE_QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'];

/// PowerShell single-quote escaping: doubles ALL 5 PowerShell single-quote
/// delimiters (`'`, `\u{2018}`, `\u{2019}`, `\u{201A}`, `\u{201B}`), preventing
/// CWE-78 string breakout and parse errors on NTFS paths containing curly or
/// typographic quotes (e.g. `C:\Users\O’Brien\...`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn ps_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if PS_SINGLE_QUOTES.contains(&ch) {
            out.push(ch);
            out.push(ch);
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Pure script builder for [`ensure_program_rules`]: returns `(inner, outer)`
/// PowerShell scripts with full-argument `'program=...'` single-quoting and
/// `-EncodedCommand` elevation framing.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn build_ensure_program_rules_scripts(
    rule_name: &str,
    program_str: &str,
    transcript: &str,
) -> (String, String) {
    // PowerShell single-quoted strings escape all 5 single-quote delimiters by
    // doubling them — required for paths containing spaces or quotes (e.g.
    // C:\Users\O'Brien\Fry Edge Miner\… or C:\Users\O’Brien\…).
    // Quote the ENTIRE `program=...` token so PowerShell does not split at spaces.
    let netsh_cmds: Vec<String> = reconcile_commands(rule_name, program_str)
        .into_iter()
        .map(|argv| {
            let quoted: Vec<String> = argv
                .iter()
                .map(|a| {
                    if a.starts_with("program=")
                        || a.starts_with("name=")
                        || a.contains(char::is_whitespace)
                        || a.contains(PS_SINGLE_QUOTES)
                    {
                        ps_quote(a)
                    } else {
                        a.clone()
                    }
                })
                .collect();
            format!("netsh {}", quoted.join(" "))
        })
        .collect();
    let netsh_script = netsh_cmds
        .into_iter()
        .enumerate()
        .map(|(idx, cmd)| {
            if idx == 0 {
                format!("{cmd} | Out-Null; $LASTEXITCODE = 0")
            } else {
                format!("{cmd}; if ($LASTEXITCODE -ne 0) {{ $rc = $LASTEXITCODE }}")
            }
        })
        .collect::<Vec<_>>()
        .join("; ");

    // Inner elevated command; Start-Process -Wait keeps the outer (unelevated)
    // powershell blocking until the elevated one exits. Pass via -EncodedCommand
    // so Start-Process never splits/strips quotes across the UAC boundary.
    let inner = format!(
        "$rc = 0; Start-Transcript -Path {} | Out-Null; {}; Stop-Transcript | Out-Null; exit $rc",
        ps_quote(transcript),
        netsh_script
    );
    let quoted_inner = ps_quote(&inner);
    let outer = format!(
        "$ErrorActionPreference = 'Stop'; try {{ $c = {quoted_inner}; $e = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($c)); $p = Start-Process -FilePath powershell -ArgumentList '-NoProfile','-WindowStyle','Hidden','-EncodedCommand',$e -Verb RunAs -WindowStyle Hidden -Wait -PassThru; if ($null -eq $p) {{ exit 3 }}; exit $p.ExitCode }} catch {{ exit 2 }}"
    );
    (inner, outer)
}

/// Ensure inbound+outbound allow rules exist for `program` under `rule_name`.
/// No-op when the rule already points at this exact path. Rule creation needs
/// elevation → ONE `RunAs` PowerShell shot (single UAC prompt), transcript to
/// the FEM log dir, parent blocks on the exit code. Failure is non-fatal —
/// the caller keeps starting the integration (Windows will simply prompt).
pub fn ensure_program_rules(
    rule_name: &str,
    program: &Path,
    purpose: &'static str,
    trigger: crate::elevation_gate::ElevationTrigger,
) -> Result<()> {
    #[cfg(not(windows))]
    {
        let _ = (rule_name, program, purpose, trigger);
        Ok(())
    }
    #[cfg(windows)]
    {
        let program_str = program.to_string_lossy().to_string();
        if let Some(existing) = current_rule_program(rule_name) {
            if existing == program_str.to_lowercase() {
                info!(
                    rule = rule_name,
                    "Firewall rule already matches binary path"
                );
                return Ok(());
            }
            info!(rule = rule_name, old = %existing, new = %program_str, "Firewall rule path is stale — refreshing");
        } else {
            info!(rule = rule_name, program = %program_str, "Firewall rule missing — creating");
        }

        let log_dir = dirs::data_local_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("FryEdgeMiner")
            .join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        let transcript = log_dir.join(format!("firewall-{}.log", chrono::Utc::now().timestamp()));

        let (_inner, outer) = build_ensure_program_rules_scripts(
            rule_name,
            &program_str,
            &transcript.display().to_string(),
        );

        // B3: the prompt goes through the elevation gate, so FEM never raises UAC
        // on its own — an Automatic trigger is refused before the shot is fired,
        // and a UserClick gets exactly one attempt per target per process run. The
        // attempt key carries the target so a genuinely NEW binary path re-arms
        // that one attempt instead of being silently suppressed.
        let attempt_key = format!("{rule_name}|{}", program_str.to_lowercase());
        let outcome = crate::elevation_gate::run_elevated(purpose, &attempt_key, trigger, || {
            // UAC_ANSWER_TIMEOUT, not PROBE_TIMEOUT: this blocks on a HUMAN
            // answering a consent dialog, which the 20 s probe budget cannot cover.
            let out = crate::supervisor::platform::command("powershell")
                .args(["-NoProfile", "-Command", &outer])
                .output_bounded(crate::supervisor::platform::UAC_ANSWER_TIMEOUT)?;
            if out.status.success() {
                info!(rule = rule_name, transcript = %transcript.display(), "Firewall rules reconciled");
                return Ok(());
            }
            // 1223 = UAC declined. Reported as PermissionDenied so the gate
            // recognises a decline and shows the approval message rather than a
            // raw exit code.
            if crate::elevation_gate::is_declined(out.status.code(), None) {
                return Err(anyhow::Error::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "firewall rule creation declined (exit {:?})",
                        out.status.code()
                    ),
                )));
            }
            anyhow::bail!(
                "firewall rule creation failed (exit {:?})",
                out.status.code()
            )
        });

        match outcome {
            Ok(()) => Ok(()),
            Err(skipped) => {
                warn!(
                    rule = rule_name,
                    reason = %skipped,
                    "Firewall rules not reconciled — continuing without them"
                );
                anyhow::bail!("{skipped}")
            }
        }
    }
}

/// Delete the rules (elevated, warn-only). Used by force-clean/uninstall.
pub fn delete_rules(
    rule_name: &str,
    purpose: &'static str,
    trigger: crate::elevation_gate::ElevationTrigger,
) {
    #[cfg(not(windows))]
    {
        let _ = (rule_name, purpose, trigger);
    }
    #[cfg(windows)]
    {
        if current_rule_program(rule_name).is_none() {
            return;
        }
        let name_arg = ps_quote(&format!("name={rule_name}"));
        let outer = format!(
        "$ErrorActionPreference = 'Stop'; try {{ $p = Start-Process -FilePath netsh -ArgumentList 'advfirewall','firewall','delete','rule',{name_arg} -Verb RunAs -WindowStyle Hidden -Wait -PassThru; if ($null -eq $p) {{ exit 3 }}; exit $p.ExitCode }} catch {{ exit 2 }}"
    );
        let attempt_key = format!("delete|{rule_name}");
        let outcome = crate::elevation_gate::run_elevated(purpose, &attempt_key, trigger, || {
            // Same human-answer budget as the create path.
            let o = crate::supervisor::platform::command("powershell")
                .args(["-NoProfile", "-Command", &outer])
                .output_bounded(crate::supervisor::platform::UAC_ANSWER_TIMEOUT)?;
            if o.status.success() {
                return Ok(());
            }
            anyhow::bail!("firewall rule delete failed (exit {:?})", o.status.code())
        });
        match outcome {
            Ok(()) => info!(rule = rule_name, "Firewall rules deleted"),
            Err(skipped) => {
                warn!(rule = rule_name, reason = %skipped, "Firewall rule delete skipped")
            }
        }
    }
}

/// D-C5-2: what Windows Firewall says about frynode's inbound allow rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleVerdict {
    /// An enabled inbound allow rule for this exact program covers every
    /// active network profile.
    Admitted,
    Missing,
    Disabled,
    /// Rules of this name exist, but none is an inbound allow rule.
    NotInboundAllow,
    WrongProgram,
    ProfileNotCovered,
    /// The listing could not be produced, or was cut short.
    Unreadable,
}

/// D-C5-2: the PowerShell that lists every rule named `rule_name` and the
/// active network categories, one fact per line, then `END`. It prints enum
/// NAMES (Inbound, True, Allow, Any, Public), which Windows does not translate;
/// netsh's labels and values are localized, so a netsh parse would never admit
/// the rule on a non-English Windows. Any error exits 3 without `END`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn rule_listing_script(rule_name: &str) -> String {
    let name = ps_quote(rule_name);
    format!(
        "$ErrorActionPreference = 'Stop'; try {{ \
         [Console]::OutputEncoding = [Text.Encoding]::UTF8; \
         Get-NetFirewallRule -DisplayName {name} -ErrorAction SilentlyContinue | ForEach-Object {{ \
         $f = $_ | Get-NetFirewallApplicationFilter; \
         'RULE|' + $_.Direction + '|' + $_.Enabled + '|' + $_.Action + '|' + $_.Profile + '|' + $f.Program }}; \
         Get-NetConnectionProfile -ErrorAction SilentlyContinue | ForEach-Object {{ 'NET|' + $_.NetworkCategory }}; \
         'END' }} catch {{ exit 3 }}"
    )
}

/// D-C5-2 / R9: locale-independent PowerShell fallback that queries Windows
/// Firewall rules matching `program`'s leaf executable name via
/// `Get-NetFirewallApplicationFilter` regardless of rule `DisplayName`.
/// Filtering by the leaf filename inside `Where-Object` BEFORE piping to
/// `Get-NetFirewallRule` avoids 500+ N+1 CIM round-trips and keeps stdout
/// well under 1 KB while still catching rules created manually (or via Windows
/// Security Alert "Allow access") on non-English Windows where `netsh` is localized.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn rule_listing_by_program_script(program: &str) -> String {
    let norm = normalize_program(program);
    let leaf = norm
        .rsplit('\\')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("frynode.exe");
    let quoted_leaf = ps_quote(leaf);
    let quoted_suffix = ps_quote(&format!("\\{leaf}"));
    format!(
        "$ErrorActionPreference = 'Stop'; try {{ \
         [Console]::OutputEncoding = [Text.Encoding]::UTF8; \
         $leaf = {quoted_leaf}; $suffix = {quoted_suffix}; \
         Get-NetFirewallApplicationFilter -ErrorAction SilentlyContinue | Where-Object {{ \
         $_.Program -and $_.Program -ne 'Any' -and ($_.Program.ToLowerInvariant().EndsWith($suffix) -or $_.Program.ToLowerInvariant() -eq $leaf) \
         }} | ForEach-Object {{ \
         $prog = $_.Program; \
         $_ | Get-NetFirewallRule -ErrorAction SilentlyContinue | ForEach-Object {{ \
         'RULE|' + $_.Direction + '|' + $_.Enabled + '|' + $_.Action + '|' + $_.Profile + '|' + $prog }} }}; \
         Get-NetConnectionProfile -ErrorAction SilentlyContinue | ForEach-Object {{ 'NET|' + $_.NetworkCategory }}; \
         'END' }} catch {{ exit 3 }}"
    )
}

#[cfg_attr(not(windows), allow(dead_code))]
fn rule_listing_by_program(program: &str) -> Option<String> {
    let out = crate::supervisor::platform::command("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &rule_listing_by_program_script(program),
        ])
        .output_bounded(crate::supervisor::platform::PROBE_TIMEOUT)
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// D-C5-2: the listing `rule_verdict` reads. Unelevated — reading rules needs
/// no admin — and bounded by PROBE_TIMEOUT. `None` when PowerShell failed or
/// timed out.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn rule_listing(rule_name: &str) -> Option<String> {
    let out = crate::supervisor::platform::command("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &rule_listing_script(rule_name),
        ])
        .output_bounded(crate::supervisor::platform::PROBE_TIMEOUT)
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// PURE (D-C5-2): does the listing hold an enabled inbound allow rule for
/// `program` that covers every active network profile? Fails closed: a missing
/// or cut-short listing is `Unreadable`, never `Admitted`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn rule_verdict(listing: Option<&str>, program: &str) -> RuleVerdict {
    verdict_for(listing, program, "Inbound")
}

/// PURE: the same check for the OUTBOUND allow rule hardening also installs.
/// A rule of the wrong direction or action reads as `NotInboundAllow`, the one
/// "right name, wrong kind" verdict.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn outbound_rule_verdict(listing: Option<&str>, program: &str) -> RuleVerdict {
    verdict_for(listing, program, "Outbound")
}

#[cfg_attr(not(windows), allow(dead_code))]
fn verdict_for(listing: Option<&str>, program: &str, wanted_dir: &str) -> RuleVerdict {
    let Some(listing) = listing else {
        return RuleVerdict::Unreadable;
    };
    let lines: Vec<&str> = listing.lines().map(str::trim).collect();
    if !lines.contains(&"END") {
        return RuleVerdict::Unreadable;
    }
    let mut active: Vec<&str> = lines
        .iter()
        .filter_map(|l| l.strip_prefix("NET|"))
        .map(|c| match c.trim() {
            "DomainAuthenticated" => "Domain",
            other => other,
        })
        .collect();
    // Windows puts a network it cannot identify on the Public profile.
    if active.is_empty() {
        active.push("Public");
    }
    let wanted = normalize_program(program);
    // Report the failure closest to a usable rule.
    let rank = |v: RuleVerdict| match v {
        RuleVerdict::Missing => 0,
        RuleVerdict::NotInboundAllow => 1,
        RuleVerdict::WrongProgram => 2,
        RuleVerdict::Disabled => 3,
        _ => 4,
    };
    let mut closest = RuleVerdict::Missing;
    for rule in lines.iter().filter_map(|l| l.strip_prefix("RULE|")) {
        let f: Vec<&str> = rule.splitn(5, '|').map(str::trim).collect();
        let [direction, enabled, action, profile, rule_program] = f[..] else {
            continue;
        };
        let verdict = if !direction.eq_ignore_ascii_case(wanted_dir)
            || !action.eq_ignore_ascii_case("Allow")
        {
            RuleVerdict::NotInboundAllow
        } else if !enabled.eq_ignore_ascii_case("True") {
            RuleVerdict::Disabled
        } else if normalize_program(rule_program) != wanted {
            RuleVerdict::WrongProgram
        } else if !profile_covers(profile, &active) {
            RuleVerdict::ProfileNotCovered
        } else {
            return RuleVerdict::Admitted;
        };
        if rank(verdict) > rank(closest) {
            closest = verdict;
        }
    }
    closest
}

/// `Any`, or a list such as `Domain, Private` naming every active profile.
#[cfg_attr(not(windows), allow(dead_code))]
fn profile_covers(profile: &str, active: &[&str]) -> bool {
    if profile.eq_ignore_ascii_case("Any") {
        return true;
    }
    let covered: Vec<&str> = profile.split(',').map(str::trim).collect();
    active
        .iter()
        .all(|a| covered.iter().any(|c| c.eq_ignore_ascii_case(a)))
}

/// PURE (D-C5-2): a program path in the one spelling rule and binary are
/// compared in. When the expanded path exists on disk, canonicalize it first
/// so Windows 8.3 short paths (`FRYEDG~1`) match their full long paths.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn normalize_program(program: &str) -> String {
    let pre = normalize_program_with(program, |name| std::env::var(name).ok());
    if let Ok(canon) = std::fs::canonicalize(&pre) {
        normalize_program_with(&canon.to_string_lossy(), |name| std::env::var(name).ok())
    } else {
        pre
    }
}

/// `normalize_program` with the environment injected: surrounding quotes and
/// spaces dropped, `%VAR%` expanded (case-insensitively), `/` read as `\`,
/// NT/device prefixes (`\\?\UNC\`, `\\?\`, `\??\`, `\\.\`) normalized, `.`/`..`
/// segments resolved, duplicate/trailing separators cleaned, and case folded,
/// as Windows paths compare.
#[cfg_attr(not(windows), allow(dead_code))]
fn normalize_program_with(program: &str, env: impl Fn(&str) -> Option<String>) -> String {
    let mut rest = program.trim().trim_matches('"').trim_matches('\'');
    let mut expanded = String::new();
    while let Some(start) = rest.find('%') {
        let Some(len) = rest[start + 1..].find('%') else {
            break;
        };
        let name = &rest[start + 1..start + 1 + len];
        expanded.push_str(&rest[..start]);
        let resolved = env(name)
            .or_else(|| env(&name.to_ascii_uppercase()))
            .or_else(|| env(&name.to_ascii_lowercase()));
        match resolved {
            Some(value) => expanded.push_str(&value),
            None => expanded.push_str(&rest[start..start + len + 2]),
        }
        rest = &rest[start + len + 2..];
    }
    expanded.push_str(rest);
    let slashed = expanded.replace('/', "\\");
    let slashed_lower = slashed.to_ascii_lowercase();
    let normalized_prefix =
        if slashed_lower.starts_with("\\\\?\\unc\\") || slashed_lower.starts_with("\\??\\unc\\") {
            format!("\\\\{}", &slashed[8..])
        } else if let Some(s) = slashed.strip_prefix("\\\\?\\") {
            s.to_string()
        } else if let Some(s) = slashed.strip_prefix("\\??\\") {
            s.to_string()
        } else if let Some(s) = slashed.strip_prefix("\\\\.\\") {
            s.to_string()
        } else {
            slashed
        };
    let is_unc = normalized_prefix.starts_with("\\\\");
    let body = if is_unc {
        normalized_prefix.trim_start_matches('\\')
    } else {
        normalized_prefix.as_str()
    };
    let mut segments: Vec<&str> = Vec::new();
    for seg in body.split('\\') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            // Never pop a Windows drive prefix (`C:`) or UNC root (`\\server\share`).
            let min_segments = if is_unc {
                2
            } else if segments
                .first()
                .is_some_and(|first| first.len() == 2 && first.ends_with(':'))
            {
                1
            } else {
                0
            };
            if segments.len() > min_segments {
                segments.pop();
            }
            continue;
        }
        segments.push(seg);
    }
    let joined = if is_unc {
        format!("\\\\{}", segments.join("\\"))
    } else {
        segments.join("\\")
    };
    joined.trim_end_matches('\\').to_lowercase()
}

/// Native Win32 `netsh advfirewall firewall show rule ... verbose` parser.
/// Used as a `0xe0434352`-safe fallback when PowerShell CIM (`Get-NetFirewallRule`)
/// fails or crashes on a user's machine.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn netsh_rule_verdicts(netsh_output: &str, program: &str) -> (RuleVerdict, RuleVerdict) {
    let wanted = normalize_program(program);
    let mut blocks: Vec<Vec<(String, String)>> = Vec::new();
    let mut current: Vec<(String, String)> = Vec::new();

    for raw in netsh_output.lines() {
        let line = raw.trim();
        if line.is_empty() {
            if !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
            continue;
        }
        if line.starts_with("---") {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if key == "rule name" && !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
            current.push((key, val));
        }
    }
    if !current.is_empty() {
        blocks.push(current);
    }

    let rank = |v: RuleVerdict| match v {
        RuleVerdict::Missing => 0,
        RuleVerdict::NotInboundAllow => 1,
        RuleVerdict::WrongProgram => 2,
        RuleVerdict::Disabled => 3,
        _ => 4,
    };

    let eval_dir = |wanted_dir: &str| -> RuleVerdict {
        let mut closest = RuleVerdict::Missing;
        for blk in &blocks {
            let field = |name: &str| -> Option<&str> {
                blk.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
            };
            let Some(rule_program) = field("program") else {
                continue;
            };
            if rule_program.is_empty() || rule_program.eq_ignore_ascii_case("any") {
                continue;
            }
            let dir = field("direction").unwrap_or("");
            let enabled = field("enabled").unwrap_or("");
            let action = field("action").unwrap_or("");
            let profiles = field("profiles").unwrap_or("Any");

            let dir_matches = match wanted_dir {
                "Inbound" => dir.eq_ignore_ascii_case("in") || dir.eq_ignore_ascii_case("inbound"),
                "Outbound" => {
                    dir.eq_ignore_ascii_case("out") || dir.eq_ignore_ascii_case("outbound")
                }
                _ => false,
            };

            let verdict = if normalize_program(rule_program) != wanted {
                RuleVerdict::WrongProgram
            } else if !dir_matches || !action.eq_ignore_ascii_case("allow") {
                RuleVerdict::NotInboundAllow
            } else if !(enabled.eq_ignore_ascii_case("yes") || enabled.eq_ignore_ascii_case("true"))
            {
                RuleVerdict::Disabled
            } else if !profile_covers(profiles, &["Public"])
                && !profile_covers(profiles, &["Private"])
                && !profile_covers(profiles, &["Domain"])
            {
                RuleVerdict::ProfileNotCovered
            } else {
                return RuleVerdict::Admitted;
            };

            if rank(verdict) > rank(closest) {
                closest = verdict;
            }
        }
        closest
    };

    (eval_dir("Inbound"), eval_dir("Outbound"))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn netsh_show_rule(name_arg: &str) -> Option<String> {
    let out = crate::supervisor::platform::command("netsh")
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            name_arg,
            "verbose",
        ])
        .output_bounded(crate::supervisor::platform::PROBE_TIMEOUT)
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status.success() || stdout.contains("No rules match") {
        Some(stdout)
    } else {
        None
    }
}

/// PURE (R9 / H1): combine PowerShell CIM verdicts (named + by-program) with
/// an optional profile-blind `netsh` fallback.
///
/// Security invariant: when PowerShell CIM succeeded and returned an
/// authoritative negative verdict (`ProfileNotCovered` or `Disabled`) on a
/// direction that neither PowerShell query admitted, we MUST NOT fall through
/// to profile-blind `netsh_rule_verdicts()` — `netsh` does not know the active
/// `Get-NetConnectionProfile` category and would wrongly admit a Private-only
/// rule on a Public network. `netsh` is consulted only when PowerShell was
/// `Unreadable` or did not find a matching rule (`Missing`/`WrongProgram`/
/// `NotInboundAllow`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn combine_program_rule_verdicts(
    ps_named: (RuleVerdict, RuleVerdict),
    ps_by_prog: Option<(RuleVerdict, RuleVerdict)>,
    netsh_fallback: impl FnOnce() -> Option<(RuleVerdict, RuleVerdict)>,
) -> (RuleVerdict, RuleVerdict) {
    let best_ps = |a: RuleVerdict, b: Option<RuleVerdict>| -> RuleVerdict {
        let rank = |v: RuleVerdict| match v {
            RuleVerdict::Unreadable => 0,
            RuleVerdict::Missing => 1,
            RuleVerdict::NotInboundAllow => 2,
            RuleVerdict::WrongProgram => 3,
            RuleVerdict::Disabled => 4,
            RuleVerdict::ProfileNotCovered => 5,
            RuleVerdict::Admitted => 6,
        };
        match b {
            Some(bv) if rank(bv) > rank(a) => bv,
            _ => a,
        }
    };

    let ps_in = best_ps(ps_named.0, ps_by_prog.map(|v| v.0));
    let ps_out = best_ps(ps_named.1, ps_by_prog.map(|v| v.1));
    if ps_in == RuleVerdict::Admitted && ps_out == RuleVerdict::Admitted {
        return (RuleVerdict::Admitted, RuleVerdict::Admitted);
    }

    let authoritative_negative =
        |v: RuleVerdict| matches!(v, RuleVerdict::ProfileNotCovered | RuleVerdict::Disabled);
    if authoritative_negative(ps_in) || authoritative_negative(ps_out) {
        return (ps_in, ps_out);
    }

    if let Some((nin, nout)) = netsh_fallback() {
        if nin == RuleVerdict::Admitted && nout == RuleVerdict::Admitted {
            return (RuleVerdict::Admitted, RuleVerdict::Admitted);
        }
        if ps_in == RuleVerdict::Unreadable {
            return (nin, nout);
        }
    }

    (ps_in, ps_out)
}

/// Verify inbound + outbound allow rules for `program` using PowerShell CIM
/// first (by rule name, then locale-independent by-program leaf match) and
/// falling back to native Win32 `netsh advfirewall` only when PowerShell is
/// unreadable or did not prove an authoritative profile/disabled rejection.
pub fn verify_program_rules(rule_name: &str, program: &str) -> (RuleVerdict, RuleVerdict) {
    #[cfg(not(windows))]
    {
        let _ = (rule_name, program);
        (RuleVerdict::Admitted, RuleVerdict::Admitted)
    }
    #[cfg(windows)]
    {
        let ps_listing = rule_listing(rule_name);
        let ps_named = (
            rule_verdict(ps_listing.as_deref(), program),
            outbound_rule_verdict(ps_listing.as_deref(), program),
        );
        if ps_named.0 == RuleVerdict::Admitted && ps_named.1 == RuleVerdict::Admitted {
            return (RuleVerdict::Admitted, RuleVerdict::Admitted);
        }

        let ps_by_prog = rule_listing_by_program(program).map(|listing| {
            (
                rule_verdict(Some(&listing), program),
                outbound_rule_verdict(Some(&listing), program),
            )
        });

        combine_program_rule_verdicts(ps_named, ps_by_prog, || {
            let named_out = netsh_show_rule(&format!("name={rule_name}"))?;
            let (nin, nout) = netsh_rule_verdicts(&named_out, program);
            if nin == RuleVerdict::Admitted && nout == RuleVerdict::Admitted {
                return Some((RuleVerdict::Admitted, RuleVerdict::Admitted));
            }
            if let Some(all_out) = netsh_show_rule("name=all") {
                let (ain, aout) = netsh_rule_verdicts(&all_out, program);
                return Some((ain, aout));
            }
            Some((nin, nout))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_program_line_from_netsh_verbose_output() {
        let output = "\r\nRule Name:      FEM-OlostepBrowser\r\n----------------------------------------------------------------------\r\nEnabled:        Yes\r\nDirection:      In\r\nProfiles:       Domain,Private,Public\r\nGrouping:       \r\nLocalIP:        Any\r\nRemoteIP:       Any\r\nProtocol:       Any\r\nEdge traversal: No\r\nProgram:        C:\\Users\\u\\AppData\\Local\\Olostep-Browser\\app-1.2.3\\OlostepBrowser.exe\r\nInterfaceTypes: Any\r\nSecurity:       NotRequired\r\nAction:         Allow\r\n";
        assert_eq!(
            parse_rule_program(output).as_deref(),
            Some("c:\\users\\u\\appdata\\local\\olostep-browser\\app-1.2.3\\olostepbrowser.exe")
        );
    }

    #[test]
    fn missing_program_line_is_none() {
        assert_eq!(
            parse_rule_program("No rules match the specified criteria.\r\n"),
            None
        );
    }

    #[test]
    fn reconcile_builds_delete_then_in_and_out_allow_rules() {
        let cmds = reconcile_commands("FEM-OlostepBrowser", r"C:\x\OlostepBrowser.exe");
        assert_eq!(cmds.len(), 3);
        assert_eq!(cmds[0][2], "delete");
        assert!(cmds[1].contains(&"dir=in".to_string()));
        assert!(cmds[2].contains(&"dir=out".to_string()));
        for add in &cmds[1..] {
            assert!(add.contains(&"action=allow".to_string()));
            assert!(add.contains(&r"program=C:\x\OlostepBrowser.exe".to_string()));
            assert!(add.contains(&"name=FEM-OlostepBrowser".to_string()));
        }
    }

    /// Simulate Windows PowerShell 5.1/7 `Tokenizer.ScanSingleQuotedString`
    /// starting at `quoted[0]`: consumes the opening quote, unescapes any pair
    /// of consecutive `PS_SINGLE_QUOTES` chars to the second char, and stops at
    /// the first unpaired `PS_SINGLE_QUOTES` char.
    fn ps_scan_single_quoted(quoted: &str) -> Option<(String, &str)> {
        let mut chars = quoted.char_indices();
        let (_, open) = chars.next()?;
        if !PS_SINGLE_QUOTES.contains(&open) {
            return None;
        }
        let mut out = String::new();
        while let Some((idx, ch)) = chars.next() {
            if PS_SINGLE_QUOTES.contains(&ch) {
                let mut lookahead = chars.clone();
                if let Some((_, next_ch)) = lookahead.next() {
                    if PS_SINGLE_QUOTES.contains(&next_ch) {
                        chars.next();
                        out.push(next_ch);
                        continue;
                    }
                }
                let rest = &quoted[idx + ch.len_utf8()..];
                return Some((out, rest));
            }
            out.push(ch);
        }
        None
    }

    #[test]
    fn ps_quote_doubles_all_five_powershell_single_quote_delimiters() {
        for q in PS_SINGLE_QUOTES {
            let input = format!(r"C:\Users\O{q}Brien\frynode.exe");
            let quoted = ps_quote(&input);
            let doubled = format!("{q}{q}");
            assert!(
                quoted.contains(&doubled),
                "delimiter U+{:04X} must be doubled in {quoted}",
                q as u32
            );
            let (decoded, rest) =
                ps_scan_single_quoted(&quoted).expect("must scan as one closed literal");
            assert_eq!(rest, "", "must not break out early for U+{:04X}", q as u32);
            assert_eq!(decoded, input);
        }

        let all_four_unicode = "a\u{2018}b\u{2019}c\u{201A}d\u{201B}e";
        assert_eq!(
            ps_quote(all_four_unicode),
            "'a\u{2018}\u{2018}b\u{2019}\u{2019}c\u{201A}\u{201A}d\u{201B}\u{201B}e'"
        );
    }

    #[test]
    fn ensure_program_rules_scripts_escape_unicode_quotes_and_injection_payloads() {
        let cases = [
            "C:\\Users\\O\u{2019}Brien\\frynode.exe",
            "C:\\Users\\foo\u{2019} ; calc.exe ; \u{2018}\\frynode.exe",
            "C:\\Users\\\u{2018}\u{2019}\u{201A}\u{201B}\\Fry Edge Miner\\frynode.exe",
        ];

        for prog in cases {
            let transcript =
                "C:\\Users\\O\u{2019}Brien\\AppData\\Local\\FryEdgeMiner\\logs\\fw.log";
            let (inner, outer) =
                build_ensure_program_rules_scripts("FEM-FryNode", prog, transcript);

            // Outer `$c = '...'` must round-trip `inner` verbatim without breakout.
            let c_start = outer.find("$c = ").expect("outer assigns $c") + "$c = ".len();
            let (decoded_inner, after_c) = ps_scan_single_quoted(&outer[c_start..])
                .expect("outer $c literal must stay balanced");
            assert_eq!(decoded_inner, inner);
            assert!(
                after_c.starts_with("; $e = [Convert]::ToBase64String"),
                "payload broke out of outer $c literal: {after_c}"
            );

            // Inner `Start-Transcript -Path '...'` must round-trip `transcript` verbatim.
            let tr_start = decoded_inner
                .find("Start-Transcript -Path ")
                .expect("transcript path")
                + "Start-Transcript -Path ".len();
            let (decoded_tr, after_tr) = ps_scan_single_quoted(&decoded_inner[tr_start..])
                .expect("transcript path literal must stay balanced");
            assert_eq!(decoded_tr, transcript);
            assert!(after_tr.starts_with(" | Out-Null;"));

            // Inner `'program=...'` must round-trip `program=<prog>` verbatim with zero breakout.
            let prog_start = decoded_inner.find("'program=").expect("quoted program arg");
            let (decoded_prog, after_prog) = ps_scan_single_quoted(&decoded_inner[prog_start..])
                .expect("program literal must stay balanced");
            assert_eq!(decoded_prog, format!("program={prog}"));
            assert!(
                after_prog.starts_with(" enable=yes profile=any"),
                "payload broke out of inner program arg: {after_prog}"
            );
        }

        // `rule_listing_script` must also escape Unicode single quotes cleanly.
        let listing = rule_listing_script("O\u{2019}Brien");
        assert!(
            listing.contains("-DisplayName 'O\u{2019}\u{2019}Brien'"),
            "rule_listing_script must double U+2019: {listing}"
        );
    }
}

/// Continuation #5, D-C5-2: the rule predicate behind the fryDVPN gate.
#[cfg(test)]
#[path = "fryvpn_c5_rule_predicate_tests.rs"]
mod fryvpn_c5_rule_predicate_tests;

/// A2: the outbound rule is verified like the inbound one.
#[cfg(test)]
#[path = "firewall_outbound_tests.rs"]
mod firewall_outbound_tests;
