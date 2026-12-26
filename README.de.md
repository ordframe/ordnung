![ordnung – Code-Review-Agent in Rust](assets/hero.svg)

[English](README.md) · [Downloads](https://github.com/ordframe/ordnung/releases) · [MIT-Lizenz](LICENSE)

**ordnung** prüft neue Zeilen in Git-Diffs für TypeScript, JavaScript, Rust und PHP. Die lokalen Regeln laufen ohne Netzwerk. Mit `--llm` kommt ein zweiter Durchgang mit einem OpenAI-kompatiblen Chat-Modell hinzu. Der Agent schreibt keine Änderungen in deinen Code.

## Ausprobieren

Im Verzeichnis `ordnung` mit aktuellem Rust Stable, aktuellem Git (mit `--no-lazy-fetch`) und einem C-Compiler:

```sh
cargo install --locked --path .
ordnung check --diff examples/demo.diff --format html -o review.html
```

Öffne `review.html` im Browser. Der Demo-Diff enthält absichtlich ein `debugger;` – der Befehl liefert deshalb **Exit-Code 1**. Die HTML-Datei funktioniert offline.

## Im eigenen Projekt

Im Stammverzeichnis des Git-Repositories:

```sh
ordnung init                         # .ordnung.toml und ORDNUNG.md, kein Überschreiben
ordnung rules                        # Namen der integrierten Regeln
ordnung check                        # Index und Arbeitsbaum gegen HEAD
ordnung check --staged               # nur vorgemerkte Änderungen
ordnung check --base origin/main     # gemeinsamer Vorfahr bis HEAD
git diff | ordnung check --diff - --format json
```

Neue Dateien zuerst mit `git add` vormerken. Vor dem ersten Commit vergleichen `check` und `check --staged` mit dem leeren Git-Baum. Für `--base` müssen beide Commits und ihre gemeinsame Historie lokal vorhanden sein. Dateieingabe: Git Unified Diff mit `diff --git`-Köpfen in UTF-8 bis 32 MiB. Dateitypen: `.ts`, `.tsx`, `.mts`, `.cts`, `.js`, `.jsx`, `.mjs`, `.cjs`, `.rs`, `.php`.

Bei selbst erzeugten Git-Diffs behandelt Ordnung unterstützte Quellpfade auch dann als Text, wenn `.gitattributes` sie als binär markiert. Nicht lesbares UTF-8 führt zu Exit-Code 2. Bei `--diff` kann Ordnung nur den gelieferten Patch prüfen, nicht dessen Vollständigkeit.

**Vor dem Commit:** `ordnung check --staged --fail-on warning` prüft den vorgemerkten Stand, nicht spätere Änderungen im Editor. Nach einer Korrektur die Datei erneut vormerken und denselben Befehl wiederholen. Als optionaler lokaler `pre-commit`-Hook genügt ein ausführbares Skript mit `#!/bin/sh` und `exec ordnung check --staged --fail-on warning`. Bestehende Hooks nicht überschreiben. Ein lokaler Hook ersetzt keinen verpflichtenden CI-Check.

### Teamregeln

In [`.ordnung.toml`](examples/ordnung.toml) lassen sich Schweregrade und Ausschlüsse festlegen. `exclude` ersetzt die Standardliste. Eigene Regeln prüfen jede hinzugefügte Zeile als Text, auch Kommentare und Strings. Sie gelten nur für die unterstützten Dateitypen.

```toml
fail_on = "warning"
exclude = ["**/vendor/**", "**/dist/**", "**/node_modules/**"]

[rules]
"ts.no-explicit-any" = "error"
"js.no-console" = "off"
"rust.no-unwrap" = "warning"

[[custom]]
id = "team.no-direct-fetch"
files = "src/**/*.ts"
pattern = '\bfetch\s*\('
severity = "warning"
message = "Direkter HTTP-Aufruf außerhalb des API-Clients."
suggestion = "Verwende den gemeinsamen API-Client mit Timeout und Fehlerbehandlung."
```

`--fail-on info|warning|error` überschreibt die Schwelle pro Lauf. Standard: `error`. Exit-Codes: **0** unter der Schwelle, **1** Schwelle erreicht, **2** Eingabe-, Konfigurations- oder Betriebsfehler. Bei einem KI-Fehler bleiben lokale Ergebnisse im Bericht.

### KI optional zuschalten

Schreibe projektspezifische Anforderungen in [ORDNUNG.md](examples/ORDNUNG.md), z. B. „Bei Bestellungen Geldbeträge in ganzen Cent rechnen“. Setze `ORDNUNG_API_KEY` über deinen Secret-Manager und starte `ordnung check --staged --llm`. Die voreingestellte Modellkennung ist `gpt-4.1-nano`; Verfügbarkeit und Kosten hängen vom Anbieter ab. Für einen lokalen Chat-Completions-Server kannst du den `[llm]`-Abschnitt ersetzen:

```toml
[llm]
base_url = "http://127.0.0.1:11434/v1"
model = "qwen2.5-coder:7b"
api_key_env = ""
max_input_bytes = 24000
max_output_tokens = 1200
timeout_seconds = 60
```

Das Modell muss bereits auf dem Server verfügbar sein. Eine gebündelte Anfrage pro Review begrenzt den Aufwand. Das Bytebudget gilt für System- und Nutzernachricht und ist kein Preislimit. Die KI erhält neue Zeilen aus mehreren Dateien. Ordnung verteilt das Budget reihum, damit eine große erste Datei kleinere Änderungen nicht verdrängt. Bei großen Diffs die Warnungen beachten oder den Diff aufteilen. Für Modelle, die `max_completion_tokens` statt `max_tokens` erwarten und keine feste Temperatur erlauben, im Abschnitt `[llm]` zusätzlich `reasoning = true` setzen.

**Verpflichtendes KI-Review:** Mit `require_complete = true` unter `[llm]` und `--llm` bricht Ordnung bei zu geringem Eingabebudget vor dem Versand ab. Auch eine Antwort ohne `finish_reason: "stop"` oder mit verworfenen Befunden ergibt Exit-Code 2. Die lokalen Befunde bleiben erhalten. Das prüft die Vollständigkeit der Übertragung, nicht die Qualität der Modellantwort. Ohne diese Option bleibt eine Budgetkürzung eine Warnung.

**Datenschutz:** Mit `--llm` werden Dateipfade, hinzugefügte Zeilen und Projektvorgaben an den konfigurierten Anbieter übermittelt. Unveränderte Kontextzeilen und Löschungen bleiben lokal. Ausschlüsse und Filter garantieren keine Geheimnisfreiheit. Prüfe Diff, Konfiguration, Endpunkt und Standards vor dem Versand. In CI niemals Schlüssel an fremde Branches weiterreichen. Verwende für einen KI-Job eine vertrauenswürdige Konfiguration außerhalb des Checkouts via `--config /pfad/.ordnung.toml`, einschließlich einer vertrauenswürdigen Standards-Datei daneben, und sichere den Job selbst gegen Änderungen durch den PR ab.

### GitHub und GitLab

Die Beispiele setzen einen Runner mit installiertem `ordnung` voraus und brauchen keinen KI-Schlüssel.

Mit `--base` liest Ordnung Regeln und Standards aus dem angegebenen Basis-Commit, nicht aus dem zu prüfenden Branch. Fehlt dort die Konfiguration, gelten die eingebauten Standardregeln. `--policy-ref` wählt einen separaten vertrauenswürdigen Regelstand. Eine explizite Datei via `--config` hat Vorrang. `--head` prüft den tatsächlichen Beitragsstand statt eines künstlichen Merge-Commits. Beide Optionen setzen `--base` voraus.

```sh
ordnung check --base "$BASE_SHA" --head "$HEAD_SHA" --policy-ref "$TARGET_SHA" --format github
```

- [GitHub Actions](examples/github.yml): Workflow nach `.github/workflows/ordnung.yml` kopieren und das Runner-Label anpassen. `--format github` liefert Anmerkungen für den Actions-Lauf.
- [GitLab CI](examples/gitlab.yml): Job in `.gitlab-ci.yml` übernehmen. `--format gitlab` erzeugt einen Code-Quality-Bericht für Merge Requests.

GitLab prüft bei Merged Results und Merge Trains den Quellbranch mit den Regeln des Zielbranches. Fehlt eine der beiden SHAs, bricht der Job mit Exit-Code 2 ab. Bei Detached-MRs gilt für die Regeln zuerst `ORDNUNG_POLICY_REF` (optional, nur vertrauenswürdig gesetzte und lokal verfügbare Ziel-SHA verwenden), dann die Zielbranch-SHA, sonst der gemeinsame Vorfahr. In diesem letzten Fall fehlen neuere Regeländerungen des Zielbranches. `ordnung-baseline` liefert auf dem Default-Branch einen leeren Vergleichsbericht: Der MR-Bericht enthält nur neue Zeilen, ein Vollbericht als Basis würde deshalb alte Probleme fälschlich als behoben darstellen.

Die Checks selbst brauchen keine Schreibrechte. Das optionale [Kommentarwerkzeug](tools/README.md) erzeugt aus `--format json` einen PR- oder MR-Kommentar mit verlinkten Zeilen. Bei weiteren Läufen aktualisiert es den Kommentar und markiert ihn bei leerem Bericht als erledigt. Standardmäßig ist das eine Offline-Vorschau. Für die Veröffentlichung einen getrennten, geschützten Job mit vertrauenswürdigem Werkzeug, geprüfter Head-SHA und dem tatsächlichen Check-Exit-Code verwenden. Der Job darf keinen Code aus dem Beitrag ausführen.

Für GitHub-gehostete Linux-Runner enthält das Repository auch eine [Composite Action](action.yml). Sobald du dieses Repository auf GitHub bereitgestellt hast, ersetze den Schritt `Run Ordnung` durch folgenden Schritt und setze den richtigen Repositorynamen und eine feste Commit-SHA ein:

```yaml
- uses: ordframe/ordnung@COMMIT_SHA
  with:
    base: ${{ github.event.pull_request.base.sha }}
    head: ${{ github.event.pull_request.head.sha }}
    fail-on: warning
```

Die Action baut den Reviewer aus dem festgelegten Commit statt aus dem zu prüfenden Code. Der Checkout des Zielprojekts muss vorher mit `fetch-depth: 0` erfolgen.

## Fehler reproduzieren und Fix prüfen

`--repro` führt **denselben vertrauenswürdigen Regressionstest** gegen den gemeinsamen Vorfahren von Basis und HEAD sowie gegen HEAD aus. Verwende als Basis einen Stand, der den Fehler bereits enthält, wenn du einen Fix prüfen willst. Nicht eingecheckte Änderungen zählen nicht. Für mehrere Tests `--repro` wiederholen.

1. Auf einem isolierten Docker-Runner ein geprüftes Linux-Image mit `sh`, `tar`, Laufzeit und den nötigen Abhängigkeiten bereitstellen. Beispiel: `docker image inspect node:22-bookworm --format '{{index .RepoDigests 0}}'` zeigt den Digest eines bereits lokal vorhandenen Images.
2. [Beispieltest](examples/repro.toml) **außerhalb** des Checkouts ablegen, `image` durch den vollständigen Namen mit Digest ersetzen und die konkrete Fehlerbedingung anpassen. `path` ist optional und dient nur der Zuordnung des Berichts zur Datei.
3. Im Zielprojekt ausführen:

```sh
ordnung check --base origin/main --repro /trusted/add-zero.toml
```

| Basis | HEAD | Ergebnis |
|---|---|---|
| FAIL | PASS | Behoben, nach Wiederholung bestätigt |
| PASS | FAIL | Regression, nach Wiederholung bestätigt |
| FAIL | FAIL | Weiterhin reproduzierbar |
| PASS | PASS | Nicht reproduziert – kein Fixnachweis |

Der Test muss `ORDNUNG:PASS` als letzte stdout-Zeile mit Exit-Code 0 oder `ORDNUNG:FAIL` mit Exit-Code 42 für **genau den gesuchten Fehler** liefern. Ein fehlendes Modul, Timeout, unbekannter Fehler, fehlendes Docker oder widersprüchliche Wiederholung gilt nicht als Fix (Exit 2). Bestätigte Regressionen und weiter bestehende Fehler liefern Exit 1. Erfolgreiche Repro-Hinweise lösen auch mit `--fail-on info` keinen Fehler aus. Unabhängige Review-Befunde bleiben bestehen.

Die Testdefinition kommt nie automatisch aus dem PR oder der KI. Das Skript läuft nur im Container, nicht als Host-Befehl. Beide Stände werden ohne Host-Mount, Netzwerk oder automatischen Image-Download geprüft. Verwende einen eigenen kurzlebigen Runner ohne Geheimnisse: Container und Testmarker sind keine Garantie gegen manipulierten Code. Das Beispiel prüft nur das beschriebene Verhalten, nicht die gesamte Anwendung.

Der Vergleich verwendet den gesamten versionierten Git-Baum, **auch Dateien aus `exclude`**. Ausschlüsse betreffen nur die statische Analyse und das KI-Review. Lege keine Zugangsdaten im Git-Baum oder Testskript ab. Pro Git-Stand sind maximal 64 MiB unkomprimiertes Tar-Archiv erlaubt, keine Symlinks oder Submodule. Je Lauf gelten maximal 512 MiB RAM, ein CPU-Kern und der in der Testdefinition festgelegte Timeout (1–300 Sekunden). Das Image muss als nicht privilegierter Benutzer funktionieren. Für Rust, PHP und TypeScript sollten benötigte Compiler und Abhängigkeiten bereits im Image liegen.

GitHub: Der Composite Action `repro: /trusted/add-zero.toml` mitgeben. GitLab: `--repro /trusted/add-zero.toml` an den Check-Befehl hängen. Mit `--head` verwendet der Repro-Test denselben Beitragsstand wie die Diff-Prüfung, auch wenn der Runner einen synthetischen Merge-Commit ausgecheckt hat. Alle Ergebnisse stehen im GitLab-Joblog, im Code-Quality-Artefakt nur Probleme mit zugeordneter Datei. Stelle sicher, dass ein PR die Testdefinition, Runner-Konfiguration und den Job selbst nicht verändern kann.

## Grenzen und Entwicklung

JavaScript und TypeScript prüft Ordnung pro Diff-Abschnitt mit dem Oxc-Syntaxbaum. Bei unvollständigen Fragmenten, die sich auch mit ergänzender Syntax nicht parsen lassen, greift eine tokenbasierte Näherung. Rust und PHP verwenden lokale Heuristiken. Das ist keine vollständige Typ- oder Datenflussanalyse und ersetzt weder `tsc`, Clippy, PHPStan noch Tests. Nur neue Zeilen erhalten Befunde; reine Löschungen bleiben ungeprüft. KI-Hinweise vor der Übernahme verifizieren.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s tools -p 'test_*.py'
python3 tests/ci/test_ci_pipelines.py  # lokale Git-Repos, Bash und PyYAML oder Ruby
cargo build --locked --release
python3 examples/benchmark.py  # optional: 10.000 synthetische Zeilen ohne Befunde
```
