//! What a session without the folder's files says about the folder files it left out: one
//! line each, for stderr and for the chat's first notes.

use fusor_config::ParseReport;
use fusor_tui::shown_safely;

/// One line for each read of the person's own instruction files that led into the folder
/// and was skipped: the file that asked, and the path that was not read.
pub(crate) fn skip_lines(report: &ParseReport) -> Vec<String> {
    report
        .folder_skips
        .iter()
        .map(|skip| {
            let asked = shown_safely(&skip.asked_by.to_string_lossy());
            let path = shown_safely(&skip.path.to_string_lossy());
            format!(
                "{asked} asks for {path}, which is in this folder. It was not read, since this \
                 session does not load this folder's files."
            )
        })
        .collect()
}

/// The line for a folder's `.fusorignore` whose `!` lines were dropped; none when it had
/// none.
pub(crate) fn ignore_line(dropped: usize) -> Option<String> {
    let lines = match dropped {
        0 => return None,
        1 => "1 line that starts".to_owned(),
        n => format!("{n} lines that start"),
    };
    let (they, are) = if dropped == 1 {
        ("It", "is")
    } else {
        ("They", "are")
    };
    Some(format!(
        "this folder's .fusorignore has {lines} with `!`, which would un-hide paths. {they} \
         {are} not applied, since this session does not load this folder's files; the file can \
         still hide more."
    ))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use fusor_config::FolderSkip;

    use super::*;

    #[test]
    fn a_skip_names_the_file_that_asked_and_the_path_safely() {
        let mut report = ParseReport::default();
        report.folder_skips.push(FolderSkip {
            asked_by: PathBuf::from("/home/you/.claude/CLAUDE.md"),
            path: PathBuf::from("/work/x\x1b[31m\u{202e}/IMPORTED.md"),
        });
        assert_eq!(
            skip_lines(&report),
            [
                "/home/you/.claude/CLAUDE.md asks for /work/x?[31m?/IMPORTED.md, which is in \
                 this folder. It was not read, since this session does not load this folder's \
                 files."
            ]
        );
        assert!(skip_lines(&ParseReport::default()).is_empty());
    }

    #[test]
    fn dropped_negations_are_counted_in_one_line() {
        assert_eq!(ignore_line(0), None);
        assert_eq!(
            ignore_line(1).unwrap(),
            "this folder's .fusorignore has 1 line that starts with `!`, which would un-hide \
             paths. It is not applied, since this session does not load this folder's files; \
             the file can still hide more."
        );
        assert!(ignore_line(12).unwrap().starts_with(
            "this folder's .fusorignore has 12 lines that start with `!`, which would un-hide \
             paths. They are not applied,"
        ));
    }
}
