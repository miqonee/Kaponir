//! Join local evidence to a complete mask verdict before writing the job.
//! A link is a presentation hint, never a rule, an approval or a KEEP.
use super::*;

type Span = (usize, usize, usize);

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::learning) struct DetectorMatch {
    start: usize,
    end: usize,
    extension: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
}

#[derive(Default)]
pub(super) struct Evidence {
    // One concrete replacement per source position. A hard mask does not
    // necessarily have a journal row, but still has detector provenance.
    spans: BTreeMap<Span, (String, Option<String>)>,
}

fn position(h: &Hit) -> Span {
    (h.e, h.a, h.b)
}

impl Evidence {
    pub(super) fn collect(
        st: &Shared,
        job: &Job,
        events: &Events,
        cuts: Vec<Hit>,
    ) -> anyhow::Result<Self> {
        let mut evidence = Self::default();
        for hit in cuts {
            evidence.spans.insert(position(&hit), (hit.k, None));
        }
        if job.kind == "session" {
            evidence.discovery(st, job)?;
        } else if job.snapshot {
            evidence.journal(st, job, events)?;
        }
        Ok(evidence)
    }

    fn discovery(&mut self, st: &Shared, job: &Job) -> anyhow::Result<()> {
        let Some((id, len)) = crate::web::discovery_prefix(st, &job.name, &job.source) else {
            return Ok(());
        };
        let profile = st.with_vault(|_, v| crate::discovery::load(v))?;
        for suggestion in &profile.suggestions {
            for example in &suggestion.examples {
                let (a, b) = (example.start, example.end);
                if example.document_id == id
                    && b <= len
                    && job.source.get(a..b) == Some(&suggestion.value)
                {
                    let entry = documents::document_finding(suggestion, example);
                    self.spans.insert(
                        (1, a, b),
                        (entry.kind, Some(format!("learning:{}", entry.id))),
                    );
                }
            }
        }
        Ok(())
    }

    fn journal(&mut self, st: &Shared, job: &Job, events: &Events) -> anyhow::Result<()> {
        let turn = job
            .id
            .strip_prefix("learning:job:turn:")
            .and_then(|id| id.parse().ok());
        let mut origins = BTreeMap::new();
        for e in 1..=events.len() {
            if let Some(id) = job
                .question
                .as_ref()
                .and_then(|q| q.snapshot_origin(e))
                .or(turn)
            {
                origins.entry(id).or_insert_with(Vec::new).push(e);
            }
        }
        let mut counts = st.traffic.journal_counts(|id| origins.contains_key(&id));
        if let Some(q) = &job.question
            && origins.len() == 1
        {
            for &id in q.review_ids() {
                counts
                    .entry(id)
                    .or_default()
                    .entry(*origins.keys().next().unwrap())
                    .or_default();
            }
        }
        if counts.is_empty() {
            return Ok(());
        }
        let rows = st.with_vault(|_, v| {
            Ok(v.journal_rows_by_id(&counts.keys().copied().collect::<Vec<_>>())?)
        })?;
        // A redacted journal excerpt can differ from the original message.
        // Match every occurrence against the local cuts for this exact event.
        let mut positions = BTreeMap::new();
        for (&event, fields) in &origins {
            for &e in fields {
                for (&span, (kind, _)) in self.spans.range((e, 0, 0)..(e + 1, 0, 0)) {
                    if let Some(value) = events[e - 1].1.get(span.1..span.2) {
                        positions
                            .entry((event, kind.clone(), value))
                            .or_insert_with(Vec::new)
                            .push(span);
                    }
                }
            }
        }
        for row in rows {
            if row.status != "open" {
                continue;
            }
            for (&event, &expected) in &counts[&row.id] {
                if let Some(spans) = positions.get(&(event, row.kind.clone(), row.value.as_str()))
                    && expected == spans.len()
                {
                    for span in spans {
                        self.spans.get_mut(span).unwrap().1 = Some(format!("detector:{}", row.id));
                    }
                    continue;
                }
                // A journal-only suggestion (or a restored job without the
                // live references) needs a unique, byte-for-byte excerpt.
                if row.count != 1 || row.context.is_empty() {
                    continue;
                }
                let Some([a, b]) = row.context_span else {
                    continue;
                };
                if row.context.get(a..b) != Some(&row.value) {
                    continue;
                }
                let mut matches = origins[&event].iter().flat_map(|&e| {
                    events[e - 1]
                        .1
                        .match_indices(&row.context)
                        .map(move |(offset, _)| (e, offset + a, offset + b))
                });
                if let Some(span) = matches.next()
                    && matches.next().is_none()
                {
                    let (kind, key) = self
                        .spans
                        .entry(span)
                        .or_insert_with(|| (row.kind.clone(), None));
                    if *kind == row.kind {
                        *key = Some(format!("detector:{}", row.id));
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn reconcile(&self, out: &mut Outcome) -> BTreeMap<Span, DetectorMatch> {
        let mut links = BTreeMap::new();
        if out.incomplete {
            return links;
        }
        let mut extensions = BTreeMap::<Span, Option<Span>>::new();
        let mut blocked = BTreeSet::new();
        for hit in &out.review {
            blocked.insert(position(hit));
        }
        for hit in &out.masks {
            let pos = position(hit);
            // Do not collapse crossing intervals or a mask covering multiple
            // independent detector findings into a single inferred secret.
            let mut inside = self.spans.range((hit.e, hit.a, 0)..(hit.e, hit.b, 0));
            let Some((&inner, (kind, key))) = inside.next() else {
                continue;
            };
            if kind != &hit.k
                || inner.2 > hit.b
                || inside.next().is_some()
                || self
                    .spans
                    .range(..(hit.e, hit.a, 0))
                    .next_back()
                    .is_some_and(|(&(e, _, b), _)| e == hit.e && b > hit.a)
            {
                continue;
            }
            if inner == pos {
                links.insert(
                    pos,
                    DetectorMatch {
                        start: inner.1,
                        end: inner.2,
                        extension: false,
                        key: key.clone(),
                    },
                );
            } else if !blocked.contains(&inner) {
                extensions
                    .entry(inner)
                    .and_modify(|candidate| *candidate = None)
                    .or_insert(Some(pos));
            }
        }
        let mut absorbed = BTreeSet::new();
        for (inner, outer) in extensions {
            let Some(outer) = outer else { continue };
            links.insert(
                outer,
                DetectorMatch {
                    start: inner.1,
                    end: inner.2,
                    extension: true,
                    key: self.spans[&inner].1.clone(),
                },
            );
            if links.remove(&inner).is_some() {
                absorbed.insert(inner);
            }
        }
        out.masks.retain(|hit| !absorbed.contains(&position(hit)));
        links
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask(e: usize, a: usize, b: usize) -> Hit {
        Hit {
            e,
            a,
            b,
            k: "SECRET".into(),
        }
    }

    fn result(masks: Vec<Hit>) -> Outcome {
        Outcome {
            masks,
            review: vec![],
            incomplete: false,
        }
    }

    #[test]
    fn exact_and_wider_are_one_proposal_per_position_in_either_order() {
        let mut evidence = Evidence::default();
        for e in [1, 2] {
            evidence
                .spans
                .insert((e, 4, 10), ("SECRET".into(), Some("detector:7".into())));
        }
        let wide = mask(1, 2, 14);
        for mut hits in [
            vec![wide.clone()],
            vec![mask(1, 4, 10), wide.clone()],
            vec![wide.clone(), mask(1, 4, 10)],
        ] {
            hits.push(mask(2, 4, 10));
            let mut out = result(hits);
            let links = evidence.reconcile(&mut out);
            assert_eq!(out.masks, [wide.clone(), mask(2, 4, 10)]);
            assert_eq!(links.len(), 2);
            let extended = &links[&(1, 2, 14)];
            assert!(extended.extension);
            assert_eq!((extended.start, extended.end), (4, 10));
            assert_eq!(extended.key.as_deref(), Some("detector:7"));
            assert!(!links[&(2, 4, 10)].extension);
        }
    }

    #[test]
    fn partial_crossing_conflicting_and_multi_secret_ranges_do_not_replace_evidence() {
        let mut evidence = Evidence::default();
        for span in [(1, 4, 10), (1, 15, 20)] {
            evidence.spans.insert(span, ("SECRET".into(), None));
        }
        for hits in [
            vec![mask(1, 6, 12)],
            vec![mask(1, 4, 22)],
            vec![mask(1, 3, 10), mask(1, 4, 12)],
            vec![Hit {
                k: "CUSTOM".into(),
                ..mask(1, 4, 12)
            }],
            vec![mask(2, 4, 12)],
        ] {
            let mut out = result(hits.clone());
            assert!(evidence.reconcile(&mut out).is_empty());
            assert_eq!(out.masks, hits);
        }
        let mut partial = result(vec![mask(1, 4, 10), mask(1, 4, 12)]);
        partial.incomplete = true;
        assert!(evidence.reconcile(&mut partial).is_empty());
        assert_eq!(partial.masks.len(), 2);
        let mut review = result(vec![mask(1, 4, 12)]);
        review.review.push(mask(1, 4, 10));
        assert!(evidence.reconcile(&mut review).is_empty());
    }
}
