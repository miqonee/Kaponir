use kaponir_core::{AnalyzeCtx, Candidate, Format, Input, Recognizer, kinds};

// Small, unquoted TSV exports. Column order can change between files.
pub struct Detector;

impl Recognizer for Detector {
    fn id(&self) -> &str {
        "example-client-column"
    }

    fn analyze(&self, input: &Input<'_>, _: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        if input.format != Format::Tsv || input.text.contains('"') {
            return;
        }
        let mut lines = input.text.split_inclusive('\n');
        let Some(header) = lines.next() else {
            return;
        };
        let columns = header.trim_end_matches(['\r', '\n']).split('\t');
        let width = columns.clone().count();
        let mut refs = columns
            .enumerate()
            .filter(|(_, name)| *name == "client_ref");
        let Some((index, _)) = refs.next() else {
            return;
        };
        if refs.next().is_some() {
            return;
        }

        let mut offset = header.len();
        for line in lines {
            // Count the original line ending before stripping it for parsing.
            let mut start = offset;
            offset += line.len();
            let mut fields = line.trim_end_matches(['\r', '\n']).split('\t');
            if fields.clone().count() != width {
                continue;
            }
            for field in fields.by_ref().take(index) {
                start += field.len() + 1;
            }
            let value = fields.next().expect("validated column count");
            if value.len() == 7
                && value.starts_with("CL-")
                && value[3..].bytes().all(|b| b.is_ascii_digit())
            {
                out.push(Candidate::new(
                    start,
                    start + value.len(),
                    "CLIENT",
                    kinds::category("CLIENT"),
                    self.id(),
                    0.95,
                ));
            }
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
