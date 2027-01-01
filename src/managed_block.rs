//! Locate a section without guessing which user lines belong to it.

use std::ops::Range;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Block {
    Absent,
    Complete(Range<usize>),
    /// Only the opening line is known to belong to this block.
    Unclosed(Range<usize>),
}

/// The next marker after the opening line must be its matching end.
/// Return byte ranges in the original text, including any line ending.
/// Each file format decides which lines are markers and how to trim them.
pub(crate) fn find_block(
    content: &str,
    begin: &str,
    end: &str,
    marker: fn(&str) -> Option<&str>,
) -> Block {
    let mut opening: Option<Range<usize>> = None;
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let Some(text) = marker(line.trim_end_matches(['\r', '\n'])) else {
            continue;
        };
        if let Some(range) = opening {
            return if text == end {
                Block::Complete(range.start..offset)
            } else {
                Block::Unclosed(range)
            };
        }
        if text == begin {
            opening = Some(start..offset);
        }
    }
    opening.map_or(Block::Absent, Block::Unclosed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(content: &str) -> Block {
        find_block(content, "#begin", "#end", |line| {
            line.starts_with('#').then_some(line)
        })
    }

    #[test]
    fn skips_unrelated_lines_and_keeps_original_byte_offsets() {
        assert_eq!(find("#other\ntext #begin\n"), Block::Absent);
        let prefix = "α\r\n#other\n";
        for block in ["#begin\r\nβ\n#end", "#begin\n#end\r\n"] {
            let input = format!("{prefix}{block}");
            assert_eq!(find(&input), Block::Complete(prefix.len()..input.len()));
        }
    }

    #[test]
    fn does_not_pair_an_opening_with_a_later_end_marker() {
        for rest in ["", "#begin\n#end\n", "#other\n#end\n"] {
            let input = format!("#begin\r\nuser text\n{rest}");
            assert_eq!(find(&input), Block::Unclosed(0.."#begin\r\n".len()));
        }
    }
}
