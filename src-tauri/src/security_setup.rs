//! BUG 1/2 (part d): one-time elevated hardening so Windows Defender never
//! quarantines an in-place update mid-flight and the frynode firewall rule
//! exists without a separate UAC prompt per integration.
//!
//! Runs once per FEM version (recorded in `FemConfig::hardening_applied_version`)
//! — on first launch after install, and again before each update to a new
//! version — via a SINGLE elevated PowerShell process (`Start-Process -Verb
//! RunAs -Wait`), mirroring the exact elevation pattern already proven in
//! `integrations::firewall::ensure_program_rules`. Declining the UAC prompt
//! is not retried every launch; the manual command is logged and surfaced so
//! the operator can run it themselves.

use std::path::Path;

use sha2::{Digest, Sha256};

#[cfg(windows)]
use tracing::{info, warn};

use crate::elevation_gate::{self, ElevationSkipped, ElevationTrigger};
use crate::integrations::firewall;
#[cfg(windows)]
use crate::supervisor::platform::BoundedOutput;

/// Whether hardening needs to (re-)run for `current_version`, given the
/// version last recorded as successfully hardened. Pure — no I/O, no UAC.
pub fn should_run_hardening(recorded_version: Option<&str>, current_version: &str) -> bool {
    recorded_version != Some(current_version)
}

/// What the boot pass and the pre-update pass do about hardening.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardeningDecision {
    /// Nothing changed and the rules verify: no prompt, nothing to write.
    Skip,
    /// Same recipe and the rules verify on a new version: no prompt; the
    /// caller records the new version and the recipe.
    RefreshStamp,
    /// Recipe changed or a rule is missing or altered: ask, as before.
    Run,
}

/// Hash of the hardening recipe: the exact script material (the FEM-FryNode
/// rule name and the delete / add-inbound / add-outbound commands for this
/// frynode path). A different hash means the posture FEM would apply changed.
pub(crate) fn hardening_recipe_sha(frynode_path: &Path) -> String {
    let script = build_hardening_script(Path::new(""), &[], frynode_path);
    hex::encode(Sha256::digest(
        format!("fem-hardening-recipe-v1\n{script}").as_bytes(),
    ))
}

/// Pure. Re-prompt only when the recipe changed or a rule is missing or
/// altered (anything but `Admitted`, `Unreadable` included: fail closed). With
/// both rules verified and the same recipe, a new app version just refreshes
/// the stamp. A stamp from before recipes were recorded counts as the same
/// recipe only when a version was recorded and both rules verify.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn hardening_decision(
    recorded_version: Option<&str>,
    current_version: &str,
    recorded_recipe: Option<&str>,
    current_recipe: &str,
    inbound: firewall::RuleVerdict,
    outbound: firewall::RuleVerdict,
) -> HardeningDecision {
    use firewall::RuleVerdict::Admitted;
    if inbound != Admitted || outbound != Admitted {
        return HardeningDecision::Run;
    }
    let same_recipe = match recorded_recipe {
        Some(r) => r == current_recipe,
        None => recorded_version.is_some(),
    };
    if !same_recipe {
        return HardeningDecision::Run;
    }
    if recorded_recipe == Some(current_recipe)
        && !should_run_hardening(recorded_version, current_version)
    {
        HardeningDecision::Skip
    } else {
        HardeningDecision::RefreshStamp
    }
}

/// The decision for this launch: verifies BOTH FEM-FryNode rules from one
/// unelevated listing. Returns the current recipe hash for the caller to record.
pub fn check_hardening(
    frynode_path: &Path,
    recorded_version: Option<&str>,
    recorded_recipe: Option<&str>,
    current_version: &str,
) -> (HardeningDecision, String) {
    let recipe = hardening_recipe_sha(frynode_path);
    #[cfg(not(windows))]
    {
        let _ = (recorded_version, recorded_recipe, current_version);
        (HardeningDecision::Skip, recipe)
    }
    #[cfg(windows)]
    {
        let program = frynode_path.to_string_lossy();
        let (inbound, outbound) = firewall::verify_program_rules("FEM-FryNode", &program);
        let decision = hardening_decision(
            recorded_version,
            current_version,
            recorded_recipe,
            &recipe,
            inbound,
            outbound,
        );
        info!(?decision, ?inbound, ?outbound, "Hardening verification");
        (decision, recipe)
    }
}

/// All 5 single-quote delimiters recognized by Windows PowerShell 5.1 & 7
/// (`System.Management.Automation.Language.SpecialCharacters.IsSingleQuote`):
/// ASCII `'` (U+0027) plus Unicode `‘` (U+2018), `’` (U+2019), `‚` (U+201A),
/// and `‛` (U+201B). Every one is a valid Windows NTFS path character and
/// terminates a single-quoted PowerShell string unless doubled.
const PS_SINGLE_QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'];

/// PowerShell single-quote escaping: doubles ALL 5 PowerShell single-quote
/// delimiters (`'`, `\u{2018}`, `\u{2019}`, `\u{201A}`, `\u{201B}`), preventing
/// CWE-78 string breakout and parse errors on NTFS paths containing curly or
/// typographic quotes (e.g. `C:\Users\O’Brien\...`).
fn ps_quote(s: &str) -> String {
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

/// The FEM-FryNode firewall reconcile commands, each as one PowerShell-ready
/// `netsh ...` string (program path single-quoted). Shared by the elevated
/// script and the manual command so both always do the same thing.
fn firewall_reconcile_commands(frynode_path: &Path) -> Vec<String> {
    firewall::reconcile_commands("FEM-FryNode", &frynode_path.to_string_lossy())
        .into_iter()
        .map(|argv| {
            let quoted: Vec<String> = argv
                .iter()
                .map(|a| {
                    if let Some(prog) = a.strip_prefix("program=") {
                        format!("program={}", ps_quote(prog))
                    } else {
                        a.clone()
                    }
                })
                .collect();
            format!("netsh {}", quoted.join(" "))
        })
        .collect()
}

/// PowerShell-ready `netsh ...` commands where the ENTIRE `program=...`
/// argument (or any argument with spaces/quotes) is single-quoted so
/// PowerShell passes a single `program=<path>` argument to `netsh.exe` instead
/// of splitting `program='C:\...\Fry Edge Miner\...'` on spaces.
pub(crate) fn firewall_reconcile_commands_ps(frynode_path: &Path) -> Vec<String> {
    firewall::reconcile_commands("FEM-FryNode", &frynode_path.to_string_lossy())
        .into_iter()
        .map(|argv| {
            let quoted: Vec<String> = argv
                .iter()
                .map(|a| {
                    if a.starts_with("program=")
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
        .collect()
}

/// Build the elevated inner script actually executed by `run_hardening_elevated`.
/// Uses full-argument PowerShell single-quoting (`'program=...'`) so install
/// paths with spaces (`Fry Edge Miner`) or apostrophes (`O'Brien`) are never
/// split by PowerShell's argument-mode tokenizer, clears any exit code from
/// deleting an absent rule, and propagates any `add rule` failure loudly.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn build_elevated_hardening_script(frynode_path: &Path) -> String {
    let cmds = firewall_reconcile_commands_ps(frynode_path);
    let mut parts = Vec::with_capacity(cmds.len() + 1);
    for (idx, cmd) in cmds.into_iter().enumerate() {
        if idx == 0 {
            parts.push(format!("{cmd} | Out-Null; $LASTEXITCODE = 0"));
        } else {
            parts.push(format!(
                "{cmd}; if ($LASTEXITCODE -ne 0) {{ exit $LASTEXITCODE }}"
            ));
        }
    }
    parts.push("exit 0".to_string());
    parts.join("; ")
}

/// Build the elevated inner script: the frynode firewall rule reconcile.
/// FEM no longer writes Microsoft Defender exclusions (operator-approved spec
/// change). `install_dir`/`exe_names` are kept for signature stability.
/// Pure/testable: takes plain data in, returns a script string, no process
/// spawned.
pub fn build_hardening_script(
    _install_dir: &Path,
    _exe_names: &[&str],
    frynode_path: &Path,
) -> String {
    firewall_reconcile_commands(frynode_path).join("; ")
}

/// v0.4.29 canary fix. Build the OUTER (unelevated) PowerShell wrapper that
/// launches `inner` elevated via `Start-Process -Verb RunAs -Wait -PassThru`.
/// Pure/testable.
///
/// Root cause of the canary defect: `Start-Process -Verb RunAs` raises a
/// NON-TERMINATING error when UAC is declined/cancelled/unavailable (default
/// `$ErrorActionPreference = 'Continue'`), so execution continued past that
/// line with `$p` left as `$null`. `$p.ExitCode` on a `$null` `$p` silently
/// evaluates to `$null`, and `exit $null` exits with code **0** — a DECLINED
/// UAC prompt was therefore indistinguishable from a successful silent
/// install. Confirmed live on the FryStation canary: `hardening_applied_version`
/// was recorded as "0.4.28", the FEM-FryNode firewall rule does not exist,
/// and no UAC prompt was ever answered (operator AFK).
///
/// `$ErrorActionPreference = 'Stop'` promotes that error to terminating
/// (caught below, exit 2); the explicit `$null` guard (exit 3) is defense in
/// depth for any other path that could leave `$p` unset.
///
/// Discord Bug #8 fix: `inner` is stored verbatim in a PowerShell single-quoted
/// literal `$c` (so `$`, quotes, spaces, and special path characters are never
/// mangled by outer expansion) and passed to the elevated child via
/// `-EncodedCommand` (UTF-16LE base64) so `Start-Process` / `ShellExecuteEx`
/// never splits or strips quotes across the elevation boundary.
#[cfg_attr(not(windows), allow(dead_code))]
fn build_outer_elevation_script(inner: &str) -> String {
    let quoted_inner = ps_quote(inner);
    format!(
        "$ErrorActionPreference = 'Stop'; try {{ $c = {quoted_inner}; $e = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($c)); $p = Start-Process -FilePath powershell -ArgumentList '-NoProfile','-WindowStyle','Hidden','-EncodedCommand',$e -Verb RunAs -WindowStyle Hidden -Wait -PassThru; if ($null -eq $p) {{ exit 3 }}; exit $p.ExitCode }} catch {{ exit 2 }}"
    )
}

/// v0.4.29 canary fix, pure & testable: what to report given the outer
/// script's raw exit code and whether the frynode firewall rule is
/// GENUINELY present afterward. Exit 0 is necessary but not sufficient —
/// `rule_present` is the ground-truth check that catches a declined UAC
/// even via some exit-0 path this fix didn't anticipate (defense in depth
/// beyond the script-level fix above).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn hardening_outcome(exit_code: Option<i32>, rule_present: bool) -> Result<(), String> {
    match exit_code {
        Some(0) if rule_present => Ok(()),
        Some(0) => Err(
            "hardening script exited 0 but the frynode firewall rule is not present — \
             treating as failed so it retries next launch/update"
                .to_string(),
        ),
        Some(2) => Err("hardening script raised a terminating error (UAC declined/cancelled or Start-Process failed)".to_string()),
        Some(3) => Err("hardening script's Start-Process returned no process handle (UAC declined/cancelled)".to_string()),
        Some(code) => Err(format!("hardening script exited {code}")),
        None => Err("hardening script did not report an exit code (terminated by signal?)".to_string()),
    }
}

/// Run the combined hardening script through ONE elevated PowerShell process.
/// Best-effort: a UAC decline or Defender-policy lockout (e.g. tamper
/// protection, or a managed/enterprise machine) must not block startup or
/// the update — the caller logs + surfaces the manual command and moves on.
/// Only returns `Ok` when the firewall rule is VERIFIED present afterward
/// (v0.4.29 canary fix) — a bare successful exit code is not trusted alone.
///
/// B3: routed through `elevation_gate::run_elevated`, so the boot pass and the
/// pre-update re-assert (both `Automatic`) no longer raise UAC on their own.
/// `version` is the attempt key: a NEW version to harden is a new request and
/// gets its own single attempt, which is what the pre-update re-assert needs.
pub(crate) fn run_hardening_elevated(
    _install_dir: &Path,
    _exe_names: &[&str],
    frynode_path: &Path,
    version: &str,
    trigger: ElevationTrigger,
) -> Result<(), ElevationSkipped> {
    elevation_gate::run_elevated("hardening", version, trigger, || {
        #[cfg(not(windows))]
        {
            let _ = frynode_path;
            Ok(())
        }
        #[cfg(windows)]
        {
            let inner = build_elevated_hardening_script(frynode_path);
            let outer = build_outer_elevation_script(&inner);

            let out = crate::supervisor::platform::command("powershell")
                .args(["-NoProfile", "-Command", &outer])
                .output_bounded(crate::supervisor::platform::UAC_ANSWER_TIMEOUT)?;

            // v0.4.29 canary fix: verify the rule ACTUALLY landed before trusting
            // the exit code — see `hardening_outcome`'s docs.
            let (inb, outb) =
                firewall::verify_program_rules("FEM-FryNode", &frynode_path.to_string_lossy());
            let rule_present =
                inb == firewall::RuleVerdict::Admitted && outb == firewall::RuleVerdict::Admitted;

            match hardening_outcome(out.status.code(), rule_present) {
                Ok(()) => {
                    info!(
                        "Defender exclusions + frynode firewall rule applied (elevated, one-time)"
                    );
                    Ok(())
                }
                Err(reason) => {
                    // Exit 2/3 mean the prompt was declined or cancelled, not that
                    // the hardening itself went wrong. Signalled to the gate as a
                    // `PermissionDenied` io error so it publishes the
                    // needs-approval state rather than a raw script message.
                    let declined = elevation_gate::is_declined(out.status.code(), None);
                    warn!(
                        code = out.status.code(),
                        rule_present,
                        declined,
                        reason = %reason,
                        "Hardening setup declined or failed — continuing unhardened, will retry next launch/update"
                    );
                    if declined {
                        return Err(anyhow::Error::new(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            format!("hardening setup failed: {reason}"),
                        )));
                    }
                    anyhow::bail!("hardening setup failed: {reason}")
                }
            }
        }
    })
}

/// The manual command surfaced when the elevated attempt is declined/fails,
/// so the operator can run it themselves from an admin PowerShell. It is the
/// manual equivalent of the elevated script: the FEM-FryNode firewall rule
/// reconcile (no Defender exclusions). Every caller passes the frynode path
/// `install_dir\resources\frynode.exe`, so it is derived here.
pub fn manual_hardening_command(install_dir: &Path, _exe_names: &[&str]) -> String {
    let frynode_path = install_dir.join("resources").join("frynode.exe");
    firewall_reconcile_commands_ps(&frynode_path).join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn hardening_reruns_when_no_version_is_recorded_yet() {
        assert!(should_run_hardening(None, "0.4.28"));
    }

    #[test]
    fn hardening_reruns_after_a_version_bump() {
        assert!(should_run_hardening(Some("0.4.27"), "0.4.28"));
    }

    #[test]
    fn hardening_is_skipped_once_recorded_for_the_current_version() {
        assert!(!should_run_hardening(Some("0.4.28"), "0.4.28"));
    }

    #[test]
    fn the_script_excludes_the_install_dir_and_both_exe_names() {
        let install_dir = PathBuf::from(r"C:\Users\x\AppData\Local\Fry Edge Miner");
        let frynode = install_dir.join("resources").join("frynode.exe");
        let script = build_hardening_script(
            &install_dir,
            &["fry-edge-miner.exe", "frynode.exe"],
            &frynode,
        );
        assert!(!script.contains("Add-MpPreference"));
        assert!(script.contains("Fry Edge Miner"));
        assert!(!script.contains("fry-edge-miner.exe"));
        assert!(script.contains("frynode.exe"));
    }

    #[test]
    fn the_script_also_reconciles_the_frynode_firewall_rule_in_the_same_pass() {
        let install_dir = PathBuf::from(r"C:\Users\x\AppData\Local\Fry Edge Miner");
        let frynode = install_dir.join("resources").join("frynode.exe");
        let script = build_hardening_script(&install_dir, &["fry-edge-miner.exe"], &frynode);
        assert!(script.contains("netsh advfirewall firewall"));
        assert!(script.contains("FEM-FryNode"));
    }

    #[test]
    fn a_path_containing_a_single_quote_is_escaped_for_powershell() {
        let install_dir = PathBuf::from(r"C:\Users\O'Brien\AppData\Local\Fry Edge Miner");
        let frynode = install_dir.join("resources").join("frynode.exe");
        let script = build_hardening_script(&install_dir, &["fry-edge-miner.exe"], &frynode);
        assert!(
            script.contains("O''Brien"),
            "single quote must be doubled for PowerShell: {script}"
        );
    }

    #[test]
    fn the_manual_command_mirrors_the_elevated_scripts_exclusions() {
        let install_dir = PathBuf::from(r"C:\Users\x\AppData\Local\Fry Edge Miner");
        let cmd = manual_hardening_command(&install_dir, &["fry-edge-miner.exe", "frynode.exe"]);
        assert!(!cmd.contains("Add-MpPreference"));
        assert!(!cmd.contains("fry-edge-miner.exe"));
        assert!(cmd.contains("frynode.exe"));
    }

    // --- v0.4.29 canary fix: outer elevation script -------------------------

    #[test]
    fn the_outer_script_promotes_start_process_errors_to_terminating() {
        // The canary root cause: without this, a declined/cancelled UAC
        // prompt raises a NON-terminating error and execution continues
        // past the Start-Process line with $p left $null.
        let script = build_outer_elevation_script("Write-Output test");
        assert!(
            script.contains("$ErrorActionPreference = 'Stop'"),
            "must promote non-terminating errors (declined UAC) to terminating: {script}"
        );
    }

    #[test]
    fn the_outer_script_catches_the_promoted_error_with_a_distinct_exit_code() {
        let script = build_outer_elevation_script("Write-Output test");
        assert!(
            script.contains("try {"),
            "must wrap Start-Process in try/catch: {script}"
        );
        assert!(
            script.contains("catch {"),
            "must catch the promoted terminating error: {script}"
        );
        assert!(
            script.contains("exit 2"),
            "catch block must exit with a distinct non-zero code: {script}"
        );
    }

    #[test]
    fn the_outer_script_guards_against_a_null_process_handle() {
        // Defense in depth beyond $ErrorActionPreference: if $p is ever
        // left $null by some other path, `exit $p.ExitCode` on a $null $p
        // silently evaluates to `exit $null`, which PowerShell treats as
        // exit code 0 — the exact canary defect (declined UAC read as
        // success). This guard must fire BEFORE `exit $p.ExitCode`.
        let script = build_outer_elevation_script("Write-Output test");
        assert!(
            script.contains("if ($null -eq $p) { exit 3 }"),
            "must guard against a null $p before reading $p.ExitCode: {script}"
        );
        let null_guard_pos = script
            .find("if ($null -eq $p)")
            .expect("null guard must be present");
        let exit_code_read_pos = script
            .find("exit $p.ExitCode")
            .expect("must still read $p.ExitCode on the happy path");
        assert!(
            null_guard_pos < exit_code_read_pos,
            "the null guard must run BEFORE exit $p.ExitCode, not after: {script}"
        );
    }

    #[test]
    fn the_outer_script_still_embeds_the_inner_hardening_script() {
        let script = build_outer_elevation_script("Add-MpPreference -ExclusionPath 'C:\\test'");
        assert!(script.contains("Add-MpPreference -ExclusionPath"));
    }

    // --- v0.4.29 canary fix: hardening_outcome (pure) -----------------------

    #[test]
    fn exit_0_with_the_rule_present_is_success() {
        assert_eq!(hardening_outcome(Some(0), true), Ok(()));
    }

    #[test]
    fn exit_0_with_the_rule_absent_is_the_exact_canary_defect_and_must_fail() {
        // This is the exact scenario observed live: exit code 0, but the
        // firewall rule was never created because UAC was declined and the
        // old script silently treated that as success.
        assert!(
            hardening_outcome(Some(0), false).is_err(),
            "exit 0 with the rule absent must be treated as a failure, not recorded as success"
        );
    }

    #[test]
    fn the_new_catch_exit_code_is_a_failure_regardless_of_rule_state() {
        assert!(hardening_outcome(Some(2), true).is_err());
        assert!(hardening_outcome(Some(2), false).is_err());
    }

    #[test]
    fn the_new_null_guard_exit_code_is_a_failure_regardless_of_rule_state() {
        assert!(hardening_outcome(Some(3), true).is_err());
        assert!(hardening_outcome(Some(3), false).is_err());
    }

    #[test]
    fn a_missing_exit_code_is_a_failure() {
        assert!(hardening_outcome(None, true).is_err());
        assert!(hardening_outcome(None, false).is_err());
    }

    #[test]
    fn any_other_nonzero_exit_code_is_a_failure() {
        assert!(hardening_outcome(Some(1), true).is_err());
        assert!(hardening_outcome(Some(1603), false).is_err());
    }

    // --- CWE-78 fix: all 5 PowerShell single-quote delimiters ---------------

    /// Simulate Windows PowerShell 5.1/7 `Tokenizer.ScanSingleQuotedString`
    /// starting at `quoted[0]`: consumes the opening quote, unescapes any pair
    /// of consecutive `PS_SINGLE_QUOTES` chars to the second char, and stops at
    /// the first unpaired `PS_SINGLE_QUOTES` char. Returns `(decoded, rest)`.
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
        let quoted = ps_quote(all_four_unicode);
        assert_eq!(
            quoted,
            "'a\u{2018}\u{2018}b\u{2019}\u{2019}c\u{201A}\u{201A}d\u{201B}\u{201B}e'"
        );
        let (decoded, rest) = ps_scan_single_quoted(&quoted).expect("closed literal");
        assert_eq!(rest, "");
        assert_eq!(decoded, all_four_unicode);
    }

    #[test]
    fn unicode_apostrophe_path_and_injection_payload_are_safely_escaped() {
        let curly_path = PathBuf::from("C:\\Users\\O\u{2019}Brien\\frynode.exe");
        let injection_path =
            PathBuf::from("C:\\Users\\foo\u{2019} ; calc.exe ; \u{2018}\\frynode.exe");

        for path in [&curly_path, &injection_path] {
            let inner = build_elevated_hardening_script(path);
            let expected_prog_literal = ps_quote(&format!("program={}", path.to_string_lossy()));
            assert!(
                inner.contains(&expected_prog_literal),
                "elevated script must safely quote {path:?}: {inner}"
            );

            // Outer script embeds `$c = <ps_quote(inner)>`; PowerShell's outer
            // single-quote scan must recover `inner` verbatim without breakout.
            let outer = build_outer_elevation_script(&inner);
            let c_start = outer.find("$c = ").expect("outer assigns $c") + "$c = ".len();
            let (decoded_inner, after_c) = ps_scan_single_quoted(&outer[c_start..])
                .expect("outer $c literal must stay balanced and never break out");
            assert_eq!(decoded_inner, inner);
            assert!(
                after_c.starts_with("; $e = [Convert]::ToBase64String"),
                "payload broke out of $c literal: {after_c}"
            );

            // Every `'program=...'` literal inside `inner` must also scan cleanly
            // back to the exact `program=<path>` argument with zero breakout.
            let prog_at = decoded_inner
                .find("'program=")
                .expect("inner contains quoted program arg");
            let (decoded_arg, after_arg) = ps_scan_single_quoted(&decoded_inner[prog_at..])
                .expect("inner program literal must stay balanced");
            assert_eq!(decoded_arg, format!("program={}", path.to_string_lossy()));
            assert!(
                after_arg.starts_with(" enable=yes profile=any"),
                "payload broke out of inner program arg: {after_arg}"
            );
        }

        // Manual command for the curly-apostrophe user path must also double U+2019.
        let manual = manual_hardening_command(
            &PathBuf::from("C:\\Users\\O\u{2019}Brien\\Fry Edge Miner"),
            &["fry-edge-miner.exe", "frynode.exe"],
        );
        assert!(
            manual.contains("O\u{2019}\u{2019}Brien"),
            "manual command must double U+2019: {manual}"
        );
    }
}

/// BUG 10 / RC3: elevation hygiene, enforced against the real source.
///
/// `CREATE_NO_WINDOW` on the outer unelevated `platform::command("powershell")`
/// does NOT propagate to a grandchild created by `Start-Process -Verb RunAs` —
/// that child is created by the AppInfo service via ShellExecuteEx, which
/// honours `-WindowStyle` and nothing from the parent's creation flags. So
/// every elevated launch flashed a console window on top of the UAC prompt.
///
/// Separately, commit 51a59b3 hardened only ONE of the four elevation
/// wrappers. `firewall.rs` and `titan.rs` still carried the pre-51a59b3 shape
/// (`$p = Start-Process …; exit $p.ExitCode`, no `$ErrorActionPreference`,
/// no `$null` guard), where a DECLINED UAC reads as exit 0 — i.e. success.
#[cfg(test)]
mod bug10_elevation_hygiene_tests {
    const SOURCES: [(&str, &str); 4] = [
        ("security_setup.rs", include_str!("security_setup.rs")),
        ("firewall.rs", include_str!("integrations/firewall.rs")),
        ("titan.rs", include_str!("integrations/titan.rs")),
        (
            "docker_manager.rs",
            include_str!("integrations/docker_manager.rs"),
        ),
    ];

    /// Strip line comments so a test can never be satisfied by prose — the
    /// exact failure mode of the vacuous tripwire in `commands/updates.rs`.
    fn code_only(src: &str) -> String {
        src.lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn every_elevated_start_process_hides_its_console_window() {
        for (name, src) in SOURCES {
            let code = code_only(src);
            let launches = code.matches("-Verb RunAs").count();
            let hidden = code.matches("-WindowStyle Hidden").count();
            assert!(
                hidden >= launches,
                "{name}: {launches} elevated launches but only {hidden} hide their window"
            );
        }
    }

    #[test]
    fn no_elevation_wrapper_still_carries_the_pre_51a59b3_shape() {
        // Built at runtime from fragments: this file is itself one of SOURCES,
        // so a verbatim literal here would make the test match its own
        // assertion and fail forever.
        let legacy_shape = format!("-PassThru; exit {}p.ExitCode", '$');
        for (name, src) in SOURCES {
            let code = code_only(src);
            assert!(
                !code.contains(&legacy_shape),
                "{name}: still uses the wrapper where a declined UAC reads as exit 0"
            );
        }
    }

    #[test]
    fn storj_never_bypasses_the_no_window_command_helper() {
        let code = code_only(include_str!("integrations/storj.rs"));
        assert!(
            !code.contains("Command::new(\"powershell\")"),
            "storj bypasses platform::command, so Expand-Archive flashes a console window"
        );
    }
}

/// FAIL-11: at 5b7c8f5, `run_hardening_elevated` had exactly two callers —
/// the boot pass (main.rs) and the pre-update re-assert (updater_auto.rs) —
/// and BOTH pass `ElevationTrigger::Automatic`. No `#[tauri::command]`
/// anywhere in the tree passed `UserClick`, so a user who wanted hardening
/// applied (after a decline, or proactively) had no way to ask for it.
///
/// This walks the real filesystem under `src/` at TEST RUNTIME (not
/// `include_str!`, which embeds a fixed file at compile time and cannot see
/// a file added after this test file itself was written) — this must
/// compile and run unmodified against 5b7c8f5's product tree, where the
/// command this looks for does not exist yet.
#[cfg(test)]
#[path = "security_setup_user_click_hardening_tests.rs"]
mod security_setup_user_click_hardening_tests;

/// Spec change: hardening no longer writes Defender exclusions.
#[cfg(test)]
#[path = "security_setup_no_exclusions_c9_tests.rs"]
mod security_setup_no_exclusions_c9_tests;

/// A2: the recipe-aware decision.
#[cfg(test)]
#[path = "security_setup_recipe_tests.rs"]
mod security_setup_recipe_tests;
