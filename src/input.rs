//! Opening the input and setting up the CSV reader over it.

use std::error::Error;
use crate::platform;
use crate::cli::*;

/// Where each physical line of the input starts, kept for the record being
/// read and the ones not yet written, so a record can be given the line it
/// starts on.
///
/// The CSV reader stamps a record with the position where it began reading
/// it, which is before any blank lines and comment lines it skipped on the
/// way, so its line number points at the first of those instead of at the
/// record. Counting here, as the bytes pass, gives the line an editor jumps
/// to. A line ends at a '\n', at a CRLF and at a '\r' on its own, as an
/// editor counts them, so a CRLF file counts the same as an LF one.
///
/// What is kept follows what is in flight rather than the size of the
/// input: the lines a record is read from, up to the first that is not
/// skipped, and the lines of the last two reads, where the record being read
/// ends. A run of a million blank lines, or a quoted field holding a million
/// newlines, keeps a few entries for them, each with its line number.
#[derive(Debug)]
pub(crate) struct LineStarts {
    /// Each line start kept, in order: its offset, its line number counting
    /// from 1, and its first byte, which says whether the reader skips it.
    starts: Vec<LineStart>,
    /// The comment character the reader skips lines beginning with.
    comment: Option<u8>,
    /// Where the next record will be read from. No line before the one
    /// holding it is asked about again.
    next_record: u64,
    /// Where the last two reads that brought bytes began, the later second.
    recent_reads: [u64; 2],
    /// How many line starts may gather before the ones no longer needed are
    /// let go: twice what was kept the last time, and never fewer than
    /// [`KEPT_LINE_STARTS`].
    let_go_at: usize,
    /// The number the next line to start will have.
    next_line: u64,
    /// How many bytes have passed.
    offset: u64,
    /// Whether the next byte to pass starts a line.
    at_line_start: bool,
    /// Whether the last byte passed was a '\r', which ends a line, unless the
    /// byte after it is a '\n' that ends the same one.
    after_cr: bool,
    /// Whether the last line to end was ended by a '\r' on its own.
    ended_by_cr: bool,
}

/// One line start kept in [`LineStarts`].
#[derive(Debug, Clone, Copy)]
struct LineStart {
    /// Where the line starts, in bytes from the start of the input.
    offset: u64,
    /// The line's number, counting from 1.
    line: u64,
    /// The line's first byte.
    first: u8,
    /// Whether the line before it ended at a '\r' on its own, which does not
    /// end a comment.
    after_lone_cr: bool,
    /// Whether the line before it, where that one is no longer kept, was in
    /// a comment as the reader reads one, from the start of the next record.
    comment_before: bool,
}

/// The fewest line starts gathered before the ones no longer needed are let
/// go.
const KEPT_LINE_STARTS: usize = 1 << 14;

impl LineStarts {
    /// Whether the reader skips a line that begins with FIRST: a blank line,
    /// or a comment line when a comment character is set.
    fn skips(&self, first: u8) -> bool {
        first == b'\n' || first == b'\r' || self.comment == Some(first)
    }

    /// Whether the reader passes over the line starting at START, on its way
    /// from where a record is read to where it starts: a blank line, a
    /// comment line, or the rest of a comment that ran on past a lone '\r',
    /// since only a '\n' ends one. PREVIOUS is the line start before it, or
    /// None at the start of the way; IN_COMMENT says whether that line was
    /// in a comment, and is moved on to whether this one is.
    fn passes_over(&self, start: LineStart, previous: Option<LineStart>, in_comment: &mut bool) -> bool {
        let before = match previous {
            None => false,
            Some(previous) if previous.line + 1 == start.line => *in_comment,
            Some(_) => start.comment_before,
        };
        let running_on = before && start.after_lone_cr;
        *in_comment = running_on || self.comment == Some(start.first);
        running_on || self.skips(start.first)
    }

    /// The index of the line start kept for the line holding the byte at
    /// offset AT, or None where AT is before every line kept.
    fn holding(&self, at: u64) -> Option<usize> {
        self.starts.partition_point(|start| start.offset <= at).checked_sub(1)
    }

    /// Lets go of the line starts nothing can ask about again. Kept are the
    /// line holding the start of the next record and the one after it, the
    /// first line after the one holding it that is not passed over, which is
    /// where that record starts when it is not the holding line itself, and
    /// the lines of the last two reads, which hold where the record being
    /// read ends. A line kept after lines let go carries whether the last of
    /// them was in a comment. Linear in what is kept, and done only once
    /// that has doubled, so a line costs a constant.
    fn let_go(&mut self) {
        let from = self.holding(self.next_record).unwrap_or(0);
        let recent = self.holding(self.recent_reads[0]).unwrap_or(0);
        let mut found_record = false;
        let mut in_comment = false;
        let mut previous: Option<LineStart> = None;
        let mut dropped = false;
        let mut kept = 0;
        for index in 0..self.starts.len() {
            let mut start = self.starts[index];
            let comment_before = in_comment;
            let passed_over = index >= from && self.passes_over(start, previous, &mut in_comment);
            let keep = if index < from {
                false
            } else if index <= from + 1 || index >= recent {
                true
            } else {
                !found_record && !passed_over
            };
            // Not the holding line itself: after a CRLF the next record is
            // read from the '\n', the last byte of the line before its own.
            found_record |= index > from && !passed_over;
            if index >= from {
                previous = Some(start);
            }
            if keep {
                if dropped {
                    start.comment_before = comment_before;
                }
                self.starts[kept] = start;
                kept += 1;
            }
            dropped = index >= from && !keep;
        }
        self.starts.truncate(kept);
        self.let_go_at = KEPT_LINE_STARTS.max(2 * kept);
    }
}

/// The line starts of one input, shared between the reader that counts them
/// and the run that asks.
#[derive(Debug, Clone)]
pub(crate) struct Lines(std::rc::Rc<std::cell::RefCell<LineStarts>>);

impl Lines {
    /// A count of no lines yet, for an input where lines beginning with
    /// COMMENT are skipped.
    pub(crate) fn new(comment: Option<char>) -> Self {
        Lines(std::rc::Rc::new(std::cell::RefCell::new(LineStarts {
            starts: Vec::new(),
            comment: comment.map(|character| character as u8),
            next_record: 0,
            recent_reads: [0; 2],
            let_go_at: KEPT_LINE_STARTS,
            next_line: 1,
            offset: 0,
            at_line_start: true,
            after_cr: false,
            ended_by_cr: false,
        })))
    }

    /// The line the record read from POSITION starts on: the line holding
    /// the position, moved past the blank lines, and the comment lines, that
    /// the reader skipped there. POSITION must be where the next record is
    /// read from, as last given to [`Lines::forget_before`], or, before any
    /// was, the start of the input.
    pub(crate) fn line_of(&self, position: Option<&csv::Position>) -> u64 {
        let starts = self.0.borrow();
        let Some(position) = position else { return starts.starts.first().map_or(1, |start| start.line) };
        let at = position.byte();
        let Some(mut index) = starts.holding(at) else { return position.line() };
        let kept = &starts.starts;
        // A record ended by CRLF ends at the '\r', so the next one is read
        // from the '\n', the last byte of the line, and starts on the line
        // after it.
        let mut at_line_start = kept[index].offset == at;
        if kept.get(index + 1).is_some_and(|start| start.offset == at + 1) {
            index += 1;
            at_line_start = true;
        }
        if at_line_start {
            let mut in_comment = false;
            let mut previous = None;
            while index + 1 < kept.len() && starts.passes_over(kept[index], previous, &mut in_comment) {
                previous = Some(kept[index]);
                index += 1;
            }
        }
        kept[index].line
    }

    /// The line holding the byte at offset AT, which must lie in the record
    /// just read.
    pub(crate) fn line_holding(&self, at: u64) -> u64 {
        let starts = self.0.borrow();
        starts.holding(at).map_or(1, |index| starts.starts[index].line)
    }

    /// The lines a record runs over, first and last: the line it starts on,
    /// as [`Lines::line_of`] gives it from POSITION, where it was read from,
    /// and the line holding its last byte, the one before END, where the
    /// reader stopped. The record's terminator is on its last line, a CRLF's
    /// '\r' included.
    pub(crate) fn span_of(&self, position: Option<&csv::Position>, end: &csv::Position) -> (u64, u64) {
        let first = self.line_of(position);
        (first, self.line_holding(end.byte().saturating_sub(1)).max(first))
    }

    /// How many line starts are kept.
    #[cfg(test)]
    pub(crate) fn kept(&self) -> usize {
        self.0.borrow().starts.len()
    }

    /// Says that the next record is read from NEXT, where the reader now
    /// stands, so the lines before the one holding it can be let go. They
    /// are let go as more lines come in, so a row costs a store.
    pub(crate) fn forget_before(&self, next: &csv::Position) {
        self.0.borrow_mut().next_record = next.byte();
    }
}

/// A reader that notes where each line starts as the bytes pass, into the
/// Lines it was made with. It sits next to the CSV reader, outside every other
/// wrapper, so its offsets are the ones the reader's positions count in.
pub(crate) struct CountLines<R> {
    /// The input being read.
    input: R,
    /// Where the line starts go.
    lines: Lines,
}

/// Wraps INPUT, where lines beginning with COMMENT are skipped, so its line
/// starts are noted, and returns the Lines to ask.
pub(crate) fn count_lines<R: std::io::Read>(input: R, comment: Option<char>) -> (CountLines<R>, Lines) {
    let lines = Lines::new(comment);
    (CountLines { input, lines: lines.clone() }, lines)
}

impl<R: std::io::Read> std::io::Read for CountLines<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.input.read(buffer)?;
        let bytes = &buffer[..count];
        let mut lines = self.lines.0.borrow_mut();
        if count > 0 {
            lines.recent_reads = [lines.recent_reads[1], lines.offset];
        }
        let mut at = 0;
        if lines.after_cr && count > 0 {
            lines.after_cr = false;
            lines.at_line_start = true;
            lines.ended_by_cr = bytes[0] != b'\n';
            at = usize::from(bytes[0] == b'\n');
        }
        while at < bytes.len() {
            if lines.at_line_start {
                let start = LineStart {
                    offset: lines.offset + at as u64,
                    line: lines.next_line,
                    first: bytes[at],
                    after_lone_cr: lines.ended_by_cr,
                    comment_before: false,
                };
                lines.starts.push(start);
                lines.next_line += 1;
                lines.at_line_start = false;
            }
            let Some(found) = find_line_end(&bytes[at..]) else { break };
            at += found + 1;
            if bytes[at - 1] == b'\n' {
                lines.at_line_start = true;
                lines.ended_by_cr = false;
                continue;
            }
            match bytes.get(at) {
                Some(&byte) => {
                    at += usize::from(byte == b'\n');
                    lines.at_line_start = true;
                    lines.ended_by_cr = byte != b'\n';
                },
                // Whether the line ended here or ends at a '\n' still to
                // come is for the next read to say.
                None => lines.after_cr = true,
            }
        }
        // The CSV reader passes over a byte-order mark at the very start, so
        // whether the first line is skipped is a question about the byte after it.
        if lines.offset == 0 && bytes.starts_with(BYTE_ORDER_MARK) {
            let after = bytes.get(BYTE_ORDER_MARK.len()).copied().unwrap_or(b'\n');
            lines.starts[0].first = after;
        }
        lines.offset += count as u64;
        if lines.starts.len() >= lines.let_go_at {
            lines.let_go();
        }
        Ok(count)
    }
}

/// The UTF-8 byte-order mark, which the CSV reader drops from the start of
/// its input.
const BYTE_ORDER_MARK: &[u8] = b"\xef\xbb\xbf";

/// Where the first '\n' or '\r' in BYTES is. Eight bytes are tested at a
/// time, since every byte of the input passes through here and a line is
/// about a hundred of them: a byte-by-byte loop cost a third of a plain run.
pub(crate) fn find_line_end(bytes: &[u8]) -> Option<usize> {
    const ONES: u64 = u64::from_ne_bytes([0x01; 8]);
    const HIGHS: u64 = u64::from_ne_bytes([0x80; 8]);
    const NEWLINES: u64 = u64::from_ne_bytes([b'\n'; 8]);
    const RETURNS: u64 = u64::from_ne_bytes([b'\r'; 8]);
    let (chunks, _) = bytes.as_chunks::<8>();
    let mut passed = 0;
    for chunk in chunks {
        let word = u64::from_ne_bytes(*chunk);
        let (newlines, returns) = (word ^ NEWLINES, word ^ RETURNS);
        // Non-zero exactly when some byte of the word was a '\n' or a '\r'.
        if (newlines.wrapping_sub(ONES) & !newlines | returns.wrapping_sub(ONES) & !returns) & HIGHS != 0 {
            break;
        }
        passed += 8;
    }
    bytes[passed..].iter().position(|&byte| byte == b'\n' || byte == b'\r').map(|found| passed + found)
}

/// How much of the input to look at when deciding whether it is UTF-16.
pub(crate) const ENCODING_PROBE_BYTES: usize = 512;

/// Refuses UTF-16 input up front, returning a reader over the untouched bytes
/// when it looks fine.
///
/// A byte-order mark settles it outright. Without one, pure-ASCII UTF-16 is
/// still recognisable because every second byte is NUL, and that case matters
/// more than it looks: a NUL is valid UTF-8, so nothing downstream objects to
/// it. Such a file read with --flexible would produce NUL-interleaved output
/// and exit 0, which this tool must not do.
///
/// The test is the full alternating pattern rather than merely "contains a
/// NUL", so a field that holds NUL bytes still passes through.
///
/// The probe takes what the first read that brings it to eight bytes gives,
/// rather than waiting for all of ENCODING_PROBE_BYTES: from a pipe fed a line
/// at a time, `tail -f log | csvdt -u0`, waiting would hold back every row
/// until 512 bytes had arrived. A file fills the whole probe in one read.
pub(crate) fn reject_utf16<R: std::io::Read>(mut input: R) -> Result<impl std::io::Read, Box<dyn Error>> {
    let mut probe = vec![0u8; ENCODING_PROBE_BYTES];
    let mut filled = 0;
    while filled < 8 {
        match input.read(&mut probe[filled..])? {
            0 => break,
            read => filled += read,
        }
    }
    probe.truncate(filled);

    let refuse = |label: &str| -> Box<dyn Error> {
        Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("input looks like {}, which this tool reads as text and \
                     cannot decode. Convert it first, e.g. \
                     `iconv -f UTF-16 -t UTF-8 in.csv > out.csv`", label)))
    };

    if probe.starts_with(&[0xFF, 0xFE]) {
        return Err(refuse("UTF-16LE (it starts with a byte-order mark)"));
    }
    if probe.starts_with(&[0xFE, 0xFF]) {
        return Err(refuse("UTF-16BE (it starts with a byte-order mark)"));
    }

    // Needs a few characters' worth before the pattern means anything.
    if probe.len() >= 8 {
        let paired = probe.len() / 2 * 2;
        if (1..paired).step_by(2).all(|i| probe[i] == 0) {
            return Err(refuse("UTF-16LE (every second byte is NUL, with no \
                               byte-order mark)"));
        }
        if (0..paired).step_by(2).all(|i| probe[i] == 0) {
            return Err(refuse("UTF-16BE (every second byte is NUL, with no \
                               byte-order mark)"));
        }
    }

    // Read::chain, so the bytes already consumed by the probe are put back.
    Ok(std::io::Read::chain(std::io::Cursor::new(probe), input))
}

/// Guarantees the input hands the CSV reader a final newline when '--comment'
/// is in use.
///
/// csv-core mishandles end-of-input inside a comment: its DFA treats
/// "in a comment" like "mid-record" and fabricates a record of one empty
/// field. A file whose last line is a comment with no trailing newline was
/// refused as ragged, or grew a phantom empty row under '--flexible', and a
/// comment ending in a lone \r stays in the comment the same way, since only
/// \n leaves that state. Feeding the reader one extra \n when the input did
/// not end with one closes the comment and costs an empty line, which the
/// reader skips. Active only when a comment character is set: no other
/// well-formed input misparses for want of a final newline. One malformed
/// shape does pay: an input that ends inside an unclosed quote takes the
/// fabricated \n into that field as data, so its parse differs from the
/// same input without '--comment'. Quote state is not visible from a Read
/// wrapper, and the input is already in the unclosed-quote territory KNOWN
/// LIMITS describes as mangled, so this is documented there, not defended.
///
/// The same only-\n rule bites harder mid-file: in a CR-only file (classic
/// Mac line endings), \r ends every data record but never a comment, so the
/// first comment line runs on through all the rows that follow. This shim
/// cannot help there: it acts at EOF, and rewriting \r mid-stream needs
/// the quote state a Read wrapper cannot see (a \r inside a quoted field is
/// data). Documented in KNOWN LIMITS, fixable only in csv-core's DFA.
pub(crate) struct EndInNewline<R> {
    /// The input being read.
    input: R,
    /// Whether a comment character is set, which is when the newline is owed.
    active: bool,
    /// Whether any byte has been read at all: empty input must stay empty
    /// rather than become one blank line.
    seen: bool,
    /// The last byte read, which says whether the input ended on a newline.
    last: u8,
    /// Whether the newline has been handed over already.
    appended: bool,
}

/// Wraps INPUT so it ends in a newline when a comment character is set.
pub(crate) fn end_in_newline<R: std::io::Read>(input: R, args: &ArgumentFlags) -> EndInNewline<R> {
    EndInNewline {
        input,
        active: args.read_as_comment.is_some(),
        seen: false,
        last: 0,
        appended: false,
    }
}

impl<R: std::io::Read> std::io::Read for EndInNewline<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.input.read(buffer)?;
        if count > 0 {
            self.seen = true;
            self.last = buffer[count - 1];
            return Ok(count);
        }
        if self.active && self.seen && self.last != b'\n'
            && !self.appended && !buffer.is_empty()
        {
            self.appended = true;
            buffer[0] = b'\n';
            return Ok(1);
        }
        Ok(0)
    }
}

/// The CSV reader as the options describe it: header, width, trimming,
/// delimiter, quote and comment character.
pub(crate) fn configure_reader(args: &ArgumentFlags) -> csv::ReaderBuilder {
    let mut reader_builder = csv::ReaderBuilder::new();
    // --peek reads flexibly whatever was asked for: it writes no CSV, so a
    // record of a different width is a row of a different width in a table
    // and nothing more. Refusing it would turn away the reader most likely
    // to be looking, somebody whose file is ragged and who wants to see
    // where. The refusal exists to stop uneven records reaching an output
    // that claims to be CSV, and there is no such output here.
    reader_builder
        .has_headers(args.has_headers)
        .flexible(args.flexible_record || args.peek);

    reader_builder.trim(args.whitespace_trim);

    if let Some(value) = args.input_delimiter {
        reader_builder.delimiter(value as u8);
    } else {
        reader_builder.delimiter(b',');
    }

    if args.input_quotes {
        reader_builder.quote(b'\'');
    } else {
        reader_builder.quote(b'"');
    }

    if let Some(value) = args.read_as_comment {
        reader_builder.comment(Some(value as u8));
    }

    reader_builder
}

/// A reader over INPUT, built as BUILDER says, that hands over every record,
/// the first included, and trims none of them: the run reads the header
/// itself, and trims as '--trim' asks.
///
/// Left to itself the CSV reader keeps two copies of the first record, as
/// bytes and as text, for as long as it reads, as the header it may later be
/// asked for, whether or not the input has one. One enormous field on the
/// first line then cost twice its size again. Given a header of its own
/// before it reads, it keeps nothing of the input.
pub(crate) fn every_record<R: std::io::Read>(mut builder: csv::ReaderBuilder, input: R) -> csv::Reader<R> {
    builder.has_headers(true).trim(csv::Trim::None);
    let mut reader = builder.from_reader(input);
    reader.set_headers(csv::StringRecord::new());
    reader
}

/// Whether a path can be opened and read a second time and give the same thing
/// again. A regular file can; a fifo cannot, and neither can the pipe that
/// process substitution puts behind a filename. Reading one of those twice
/// drains it on the counting pass and leaves the real pass with nothing, or,
/// for a fifo with no further writer, waits for one that never comes.
pub(crate) fn is_rereadable(path: &std::path::Path) -> bool {
    // Follows symlinks deliberately: /dev/stdin naming a redirected regular
    // file is as re-readable as the file itself.
    std::fs::metadata(path)
        .map(|data| data.file_type().is_file())
        .unwrap_or(false)
}

/// Opens a named input, saying which path failed and why. The bare io error says
/// neither: "No such file or directory (os error 2)" does not say which of a
/// script's paths that was. A directory is refused here too, rather than at
/// the first read, where it would surface as "Is a directory" from somewhere
/// inside the CSV reader, also without naming it.
pub(crate) fn open_input(path: &std::path::Path) -> Result<std::fs::File, Box<dyn Error>> {
    let named = |error: std::io::Error| -> Box<dyn Error> {
        Box::new(std::io::Error::new(
            error.kind(), format!("cannot read '{}': {error}", crate::shown::shown_path(path))))
    };

    let a_directory = || -> Box<dyn Error> {
        Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("cannot read '{}': it is a directory, not a file", crate::shown::shown_path(path))))
    };

    match platform::open_for_reading(path) {
        // Unix opens a directory quite happily and fails at the first read
        // instead, as "Is a directory" from wherever that read is made.
        Ok(file) => match file.metadata().map_err(named)?.is_dir() {
            true => Err(a_directory()),
            // Asked here rather than at the one call site that reads a file,
            // so the counting pass of '--flexible=widest' and the copy that
            // feeds its spool are covered by the same question.
            false => platform::refuse_input_that_is_also_the_output(path, &file).map(|()| file),
        },
        // Windows refuses to open one at all, and says only that access was
        // denied, which does not mention the reason. Asked here rather than
        // before the open, so the ordinary case still costs one call.
        Err(error) => match std::fs::metadata(path).map(|data| data.is_dir()) {
            Ok(true) => Err(a_directory()),
            _ => Err(named(error)),
        },
    }
}

/// Counts the fields of the widest record in the file, so a following pass can
/// pad every row out to it. Reads with has_headers(false) so the header line is
/// measured too, it may itself be the short one.
///
/// Uses ByteRecord rather than StringRecord: counting fields needs no text, so
/// this pass does no UTF-8 validation and leaves reporting a bad encoding to the
/// real pass, which can point at it properly.
pub(crate) fn scan_widest_record(args: &ArgumentFlags, path: &std::path::Path) -> Result<usize, Box<dyn Error>> {
    let mut builder = configure_reader(args);
    builder.flexible(true);
    let mut reader = every_record(builder, end_in_newline(reject_utf16(open_input(path)?)?, args));

    let mut record = csv::ByteRecord::new();
    let mut widest = 0;
    while reader.read_byte_record(&mut record)? {
        widest = widest.max(record.len());
    }
    Ok(widest)
}

/// Where a record is, as every message naming one says it: "record 3
/// (line: 4)", its number among the records counting from 0, the header
/// included, and the line it starts on, counting from 1.
pub(crate) fn record_place(line: u64, record: u64) -> String {
    format!("record {record} (line: {line})")
}

/// Puts an error the CSV reader gave in csvdt's terms. One that names a
/// record is said again with the line from LINES, the one --lines and the
/// fill log give: the reader's own count starts before the blank and comment
/// lines it skipped, and does not end a line at a lone '\r'. Any other error
/// is handed back as it was.
///
/// The CSV reader has no error for a quote that is opened and never closed: it
/// reads everything after it, newlines included, as one field, so the file
/// arrives as a record with too few fields. That is the same error a ragged
/// file gives, and the documented remedy for raggedness, --flexible,
/// accepts the mangled record rather than reporting it, so the message that
/// misdirects there is the one to say what else to look for.
pub(crate) fn locate_csv_error(error: csv::Error, lines: &Lines) -> Box<dyn Error> {
    let Some(position) = error.position() else { return error.into() };
    let place = record_place(lines.line_of(Some(position)), position.record());
    let message = match error.kind() {
        csv::ErrorKind::UnequalLengths { expected_len, len, .. } => format!(
            "CSV error: {place}: found record with {len} fields, but the previous record has {expected_len} \
             fields\nIf the file does not look ragged, check for a quote that is opened and never closed: \
             everything after it, newlines included, is read as one field, which arrives here as a record with \
             too few fields. '--flexible' would accept that record rather than report it."),
        csv::ErrorKind::Utf8 { err, .. } => format!(
            "CSV error: {place}: invalid UTF-8 in field {} near byte index {}", err.field(), err.valid_up_to()),
        csv::ErrorKind::Deserialize { err, .. } => format!("CSV error: {place}: {err}"),
        _ => return error.into(),
    };
    Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, message))
}
