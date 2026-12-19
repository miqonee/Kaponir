//! Прогон размеченного корпуса пакета: что должно быть замаскировано и что должно остаться.

use kaponir_core::{Engine, Input, MaskOptions, Masked, MemoryVault};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Case {
    pub text: String,
    /// Подстроки для скрытия. Для detector.toml проверяются точные вхождения.
    #[serde(default)]
    pub mask: Vec<String>,
    /// Подстроки, которые должны остаться без изменений.
    #[serde(default)]
    pub keep: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub cases: usize,
    pub mask_total: usize,
    pub mask_ok: usize,
    pub keep_total: usize,
    pub keep_ok: usize,
    /// (номер строки, описание ошибки, результат маскирования).
    pub failures: Vec<(usize, String, String)>,
}

impl Report {
    /// Доля чувствительных значений, которые были скрыты.
    pub fn recall(&self) -> f64 {
        if self.mask_total == 0 {
            1.0
        } else {
            self.mask_ok as f64 / self.mask_total as f64
        }
    }

    /// Доля безопасных значений, которые остались (обратное к «лишнему» маскированию).
    pub fn keep_rate(&self) -> f64 {
        if self.keep_total == 0 {
            1.0
        } else {
            self.keep_ok as f64 / self.keep_total as f64
        }
    }

    pub fn passed(&self) -> bool {
        self.failures.is_empty()
    }

    fn check_detector(&mut self, line: usize, case: &Case, id: &str, out: &Masked) {
        if case.mask.is_empty() && (!out.replacements.is_empty() || out.text != case.text) {
            self.keep_total += case.keep.len();
            self.failures.push((
                line,
                "expected an unchanged control".into(),
                out.text.clone(),
            ));
            return;
        }
        let mut public = Vec::new();
        for k in &case.keep {
            self.keep_total += 1;
            let spans = case.text.match_indices(k).map(|(i, _)| i..i + k.len());
            if !k.is_empty()
                && out.text.contains(k)
                && case.text.contains(k)
                && spans.clone().all(|span| {
                    out.replacements
                        .iter()
                        .all(|r| r.end <= span.start || r.start >= span.end)
                })
            {
                public.extend(spans);
                self.keep_ok += 1;
            } else {
                self.failures.push((
                    line,
                    format!("missing or masked keep {k:?}"),
                    out.text.clone(),
                ));
            }
        }

        // Each declared value must be masked at every private occurrence.
        // Only an explicit enclosing keep label exempts a public occurrence.
        let mut remaining: BTreeMap<_, _> = out
            .replacements
            .iter()
            .map(|r| ((r.start, r.end), r))
            .collect();
        let prefix = format!("{id}/");
        for m in &case.mask {
            self.mask_total += 1;
            let mut found = false;
            let mut complete = !m.is_empty();
            for (start, _) in case.text.match_indices(m) {
                let end = start + m.len();
                if public.iter().any(|k| k.start <= start && end <= k.end) {
                    continue;
                }
                found = true;
                complete &= remaining.remove(&(start, end)).is_some_and(|r| {
                    r.recognizer.starts_with(&prefix)
                        && r.original == *m
                        && !r.token.is_empty()
                        && r.token != *m
                });
            }
            if found && complete {
                self.mask_ok += 1;
            } else {
                self.failures.push((
                    line,
                    format!("expected {id} to mask {m:?} at every private position"),
                    out.text.clone(),
                ));
            }
        }

        if let Some(r) = remaining.values().next() {
            self.failures.push((
                line,
                format!(
                    "unexpected replacement {}..{} by {}",
                    r.start, r.end, r.recognizer
                ),
                out.text.clone(),
            ));
        }
    }
}

pub fn parse_jsonl(s: &str) -> Result<Vec<(usize, Case)>, String> {
    s.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty() && !l.trim_start().starts_with("//"))
        .map(|(i, l)| {
            serde_json::from_str(l)
                .map(|c| (i + 1, c))
                .map_err(|e| format!("line {}: {e}", i + 1))
        })
        .collect()
}

pub fn run(engine: &Engine, cases: &[(usize, Case)]) -> Report {
    run_cases(engine, cases, None)
}

/// Проверяет точные позиции и авторство замен пакета detector.toml.
pub fn run_detector(engine: &Engine, id: &str, cases: &[(usize, Case)]) -> Report {
    run_cases(engine, cases, Some(id))
}

fn run_cases(engine: &Engine, cases: &[(usize, Case)], detector: Option<&str>) -> Report {
    let mut r = Report::default();
    let opts = MaskOptions {
        journal: false,
        owner: "corpus".into(),
        ..MaskOptions::default()
    };
    for (line, case) in cases {
        let mut vault = MemoryVault::new();
        r.cases += 1;
        let out = match engine.mask(&Input::text(&case.text), &opts, &mut vault) {
            Ok(m) => m,
            Err(e) => {
                r.failures
                    .push((*line, format!("error: {e}"), String::new()));
                continue;
            }
        };
        if let Some(id) = detector {
            r.check_detector(*line, case, id, &out);
            continue;
        }
        let out = out.text;
        for m in &case.mask {
            r.mask_total += 1;
            if out.contains(m.as_str()) {
                r.failures
                    .push((*line, format!("leaked `{m}`"), out.clone()));
            } else {
                r.mask_ok += 1;
            }
        }
        for k in &case.keep {
            r.keep_total += 1;
            if out.contains(k.as_str()) {
                r.keep_ok += 1;
            } else {
                r.failures
                    .push((*line, format!("over-masked `{k}`"), out.clone()));
            }
        }
    }
    r
}
