use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const TRASH_DIR: &str = ".trash";
static TEMP_FILE_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum CoreError {
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    InvalidUtf8(PathBuf),
    NotMarkdown(PathBuf),
    NotAFile(PathBuf),
    SameFile(PathBuf),
    MissingParent(PathBuf),
    MissingFileName(PathBuf),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io {
                action,
                path,
                source,
            } => write!(f, "{action}失败（{}）：{source}", path.display()),
            Self::InvalidUtf8(path) => {
                write!(f, "文件不是有效的 UTF-8 文本：{}", path.display())
            }
            Self::NotMarkdown(path) => {
                write!(f, "只支持 .md 文件：{}", path.display())
            }
            Self::NotAFile(path) => write!(f, "不是普通文件：{}", path.display()),
            Self::SameFile(path) => {
                write!(f, "左右两侧不能是同一个文件：{}", path.display())
            }
            Self::MissingParent(path) => {
                write!(f, "文件没有可用的父目录：{}", path.display())
            }
            Self::MissingFileName(path) => {
                write!(f, "文件路径没有有效文件名：{}", path.display())
            }
        }
    }
}

impl Error for CoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum MergeError {
    SourceSave(CoreError),
    TargetSave(CoreError),
    Trash(CoreError),
}

impl fmt::Display for MergeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceSave(error) => write!(f, "保存左侧文件失败：{error}"),
            Self::TargetSave(error) => write!(f, "保存右侧文件失败：{error}"),
            Self::Trash(error) => write!(f, "目标已保存，但移动源文件失败：{error}"),
        }
    }
}

impl Error for MergeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::SourceSave(error) | Self::TargetSave(error) | Self::Trash(error) => Some(error),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LineEnding {
    #[default]
    Lf,
    Crlf,
}

impl LineEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DocumentStyle {
    pub line_ending: LineEnding,
    pub has_bom: bool,
}

#[derive(Debug, Clone)]
pub struct LoadedMarkdown {
    pub text: String,
    pub style: DocumentStyle,
}

#[derive(Debug, Clone)]
pub struct OpenedMarkdown {
    pub path: PathBuf,
    pub document: LoadedMarkdown,
}

#[derive(Debug, Clone)]
pub struct MergeOutcome {
    pub trashed_path: PathBuf,
}

pub fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

pub fn canonical_markdown_path(path: &Path) -> Result<PathBuf, CoreError> {
    let canonical = fs::canonicalize(path).map_err(|source| CoreError::Io {
        action: "读取文件路径",
        path: path.to_path_buf(),
        source,
    })?;

    if !is_markdown_path(&canonical) {
        return Err(CoreError::NotMarkdown(canonical));
    }

    let metadata = fs::metadata(&canonical).map_err(|source| CoreError::Io {
        action: "读取文件信息",
        path: canonical.clone(),
        source,
    })?;
    if !metadata.is_file() {
        return Err(CoreError::NotAFile(canonical));
    }

    Ok(canonical)
}

pub fn open_markdown(path: &Path) -> Result<OpenedMarkdown, CoreError> {
    let path = canonical_markdown_path(path)?;
    let bytes = fs::read(&path).map_err(|source| CoreError::Io {
        action: "读取",
        path: path.clone(),
        source,
    })?;

    let (bytes, has_bom) = match bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        Some(bytes) => (bytes, true),
        None => (bytes.as_slice(), false),
    };
    let content = std::str::from_utf8(bytes).map_err(|_| CoreError::InvalidUtf8(path.clone()))?;
    let line_ending = detect_line_ending(content);
    let text = normalize_newlines(content);

    Ok(OpenedMarkdown {
        path,
        document: LoadedMarkdown {
            text,
            style: DocumentStyle {
                line_ending,
                has_bom,
            },
        },
    })
}

pub fn save_markdown(path: &Path, text: &str, style: DocumentStyle) -> Result<(), CoreError> {
    let mut bytes = Vec::new();
    if style.has_bom {
        bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }

    match style.line_ending {
        LineEnding::Lf => bytes.extend_from_slice(text.as_bytes()),
        LineEnding::Crlf => {
            let normalized = normalize_newlines(text);
            bytes.extend_from_slice(normalized.replace('\n', "\r\n").as_bytes());
        }
    }

    atomic_write(path, &bytes)
}

pub fn commit_merge(
    source: &Path,
    target: &Path,
    source_text: &str,
    target_text_after_insert: &str,
    source_style: DocumentStyle,
    target_style: DocumentStyle,
) -> Result<MergeOutcome, MergeError> {
    if same_file(source, target) {
        return Err(MergeError::SourceSave(CoreError::SameFile(
            source.to_path_buf(),
        )));
    }

    save_markdown(source, source_text, source_style).map_err(MergeError::SourceSave)?;
    save_markdown(target, target_text_after_insert, target_style)
        .map_err(MergeError::TargetSave)?;
    let trashed_path = move_to_trash(source).map_err(MergeError::Trash)?;

    Ok(MergeOutcome { trashed_path })
}

pub fn move_to_trash(source: &Path) -> Result<PathBuf, CoreError> {
    let parent = source
        .parent()
        .ok_or_else(|| CoreError::MissingParent(source.to_path_buf()))?;
    let trash_dir = parent.join(TRASH_DIR);
    fs::create_dir_all(&trash_dir).map_err(|source_error| CoreError::Io {
        action: "创建 .trash 目录",
        path: trash_dir.clone(),
        source: source_error,
    })?;

    let file_name = source
        .file_name()
        .ok_or_else(|| CoreError::MissingFileName(source.to_path_buf()))?;
    let destination = available_trash_path(&trash_dir, file_name);
    fs::rename(source, &destination).map_err(|source_error| CoreError::Io {
        action: "移动到 .trash",
        path: source.to_path_buf(),
        source: source_error,
    })?;

    Ok(destination)
}

pub fn list_markdown_files(
    directory: &Path,
    excluded: &[&Path],
) -> Result<Vec<PathBuf>, CoreError> {
    let mut files = Vec::new();
    let entries = fs::read_dir(directory).map_err(|source| CoreError::Io {
        action: "读取目录",
        path: directory.to_path_buf(),
        source,
    })?;

    for entry in entries {
        let entry = entry.map_err(|source| CoreError::Io {
            action: "读取目录项",
            path: directory.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let file_name = entry.file_name();
        if file_name.to_string_lossy().starts_with('.') || !is_markdown_path(&path) {
            continue;
        }
        let metadata = fs::metadata(&path).map_err(|source| CoreError::Io {
            action: "读取文件信息",
            path: path.clone(),
            source,
        })?;
        if !metadata.is_file() || excluded.iter().any(|excluded| same_file(excluded, &path)) {
            continue;
        }
        files.push(path);
    }

    files.sort_by_key(|path| filename_key(path));
    Ok(files)
}

pub fn next_markdown_after(
    directory: &Path,
    previous_name: &Path,
    excluded: &[&Path],
) -> Result<Option<PathBuf>, CoreError> {
    let files = list_markdown_files(directory, excluded)?;
    if files.is_empty() {
        return Ok(None);
    }

    let previous_key = filename_key(previous_name);
    Ok(files
        .iter()
        .find(|path| filename_key(path) > previous_key)
        .or_else(|| files.first())
        .cloned())
}

pub fn display_text(text: &str) -> String {
    normalize_newlines(text)
}

fn detect_line_ending(text: &str) -> LineEnding {
    let crlf = text.match_indices("\r\n").count();
    let lf = text
        .as_bytes()
        .iter()
        .enumerate()
        .filter(|(index, byte)| {
            **byte == b'\n' && (*index == 0 || text.as_bytes()[*index - 1] != b'\r')
        })
        .count();

    if crlf > lf {
        LineEnding::Crlf
    } else {
        LineEnding::Lf
    }
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let parent = path
        .parent()
        .ok_or_else(|| CoreError::MissingParent(path.to_path_buf()))?;
    let file_name = path
        .file_name()
        .ok_or_else(|| CoreError::MissingFileName(path.to_path_buf()))?;
    let permissions = fs::metadata(path)
        .ok()
        .map(|metadata| metadata.permissions());
    let temp_path = unique_temp_path(parent, file_name);

    let result = (|| {
        let mut temp_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(|source| CoreError::Io {
                action: "创建临时文件",
                path: temp_path.clone(),
                source,
            })?;
        temp_file
            .write_all(bytes)
            .and_then(|_| temp_file.sync_all())
            .map_err(|source| CoreError::Io {
                action: "写入临时文件",
                path: temp_path.clone(),
                source,
            })?;
        drop(temp_file);

        if let Some(permissions) = permissions {
            fs::set_permissions(&temp_path, permissions).map_err(|source| CoreError::Io {
                action: "保留文件权限",
                path: temp_path.clone(),
                source,
            })?;
        }

        fs::rename(&temp_path, path).map_err(|source| CoreError::Io {
            action: "替换",
            path: path.to_path_buf(),
            source,
        })?;

        if let Ok(directory) = File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn unique_temp_path(parent: &Path, file_name: &std::ffi::OsStr) -> PathBuf {
    let id = TEMP_FILE_ID.fetch_add(1, Ordering::Relaxed);
    let mut temp_name = OsString::from(".");
    temp_name.push(file_name);
    temp_name.push(format!(".notes-organizer-{}-{id}.tmp", std::process::id()));
    parent.join(temp_name)
}

fn available_trash_path(trash_dir: &Path, file_name: &std::ffi::OsStr) -> PathBuf {
    let original = trash_dir.join(file_name);
    if !path_exists(&original) {
        return original;
    }

    let source = Path::new(file_name);
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let extension = source
        .extension()
        .map(|extension| extension.to_string_lossy().into_owned());

    for index in 1_u64.. {
        let mut candidate_name = format!("{stem} ({index})");
        if let Some(extension) = &extension {
            candidate_name.push('.');
            candidate_name.push_str(extension);
        }
        let candidate = trash_dir.join(candidate_name);
        if !path_exists(&candidate) {
            return candidate;
        }
    }

    unreachable!("u64 trash filename sequence cannot be exhausted in practice")
}

fn path_exists(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

fn filename_key(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn same_file(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }

    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_ID: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let id = TEST_DIR_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "notes-organizer-test-{}-{id}-{name}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, contents: &[u8]) {
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn scans_only_visible_regular_markdown_files_in_stable_order() {
        let dir = TestDir::new("scan");
        write(&dir.path().join("Beta.md"), b"b");
        write(&dir.path().join("alpha.MD"), b"a");
        write(&dir.path().join(".hidden.md"), b"h");
        write(&dir.path().join("notes.txt"), b"n");
        fs::create_dir(dir.path().join("folder.md")).unwrap();

        let files = list_markdown_files(dir.path(), &[]).unwrap();
        let names: Vec<_> = files
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();

        assert_eq!(names, ["alpha.MD", "Beta.md"]);
    }

    #[test]
    fn cycles_after_the_current_filename_and_skips_target() {
        let dir = TestDir::new("cycle");
        let a = dir.path().join("a.md");
        let b = dir.path().join("b.md");
        let c = dir.path().join("c.md");
        write(&a, b"a");
        write(&b, b"b");
        write(&c, b"c");

        assert_eq!(
            next_markdown_after(dir.path(), &b, &[]).unwrap(),
            Some(c.clone())
        );
        assert_eq!(
            next_markdown_after(dir.path(), &c, &[b.as_path()]).unwrap(),
            Some(dir.path().join("a.md"))
        );
    }

    #[test]
    fn reads_bom_and_crlf_without_exposing_them_to_the_editor() {
        let dir = TestDir::new("read-style");
        let file = dir.path().join("note.md");
        write(&file, b"\xEF\xBB\xBFone\r\ntwo\r\nthree");

        let opened = open_markdown(&file).unwrap();
        assert_eq!(opened.document.text, "one\ntwo\nthree");
        assert_eq!(opened.document.style.line_ending, LineEnding::Crlf);
        assert!(opened.document.style.has_bom);
    }

    #[test]
    fn saves_with_the_original_newline_style_and_bom() {
        let dir = TestDir::new("save-style");
        let file = dir.path().join("note.md");
        write(&file, b"old");
        let style = DocumentStyle {
            line_ending: LineEnding::Crlf,
            has_bom: true,
        };

        save_markdown(&file, "one\ntwo\n", style).unwrap();

        assert_eq!(fs::read(file).unwrap(), b"\xEF\xBB\xBFone\r\ntwo\r\n");
    }

    #[test]
    fn renames_colliding_trash_files_without_overwriting() {
        let dir = TestDir::new("trash-collision");
        let trash = dir.path().join(TRASH_DIR);
        fs::create_dir(&trash).unwrap();
        write(&trash.join("note.md"), b"first");

        let source = dir.path().join("note.md");
        write(&source, b"second");
        let moved = move_to_trash(&source).unwrap();

        assert_eq!(moved, trash.join("note (1).md"));
        assert!(!source.exists());
        assert_eq!(fs::read(trash.join("note.md")).unwrap(), b"first");
        assert_eq!(fs::read(moved).unwrap(), b"second");
    }

    #[test]
    fn merge_saves_both_documents_before_moving_the_source() {
        let dir = TestDir::new("merge");
        let source = dir.path().join("small.md");
        let target = dir.path().join("large.md");
        write(&source, b"edited small");
        write(&target, b"before");

        let outcome = commit_merge(
            &source,
            &target,
            "edited small",
            "before\nedited small",
            DocumentStyle::default(),
            DocumentStyle::default(),
        )
        .unwrap();

        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), b"before\nedited small");
        assert_eq!(fs::read(outcome.trashed_path).unwrap(), b"edited small");
    }

    #[test]
    fn target_save_failure_keeps_source_in_place() {
        let dir = TestDir::new("merge-target-failure");
        let source = dir.path().join("small.md");
        let target = dir.path().join("missing").join("large.md");
        write(&source, b"small");

        let error = commit_merge(
            &source,
            &target,
            "small",
            "target",
            DocumentStyle::default(),
            DocumentStyle::default(),
        )
        .unwrap_err();

        assert!(matches!(error, MergeError::TargetSave(_)));
        assert!(source.exists());
        assert!(!dir.path().join(TRASH_DIR).exists());
    }

    #[test]
    fn refuses_to_merge_a_document_into_itself() {
        let dir = TestDir::new("merge-same");
        let source = dir.path().join("same.md");
        write(&source, b"text");

        let error = commit_merge(
            &source,
            &source,
            "text",
            "text",
            DocumentStyle::default(),
            DocumentStyle::default(),
        )
        .unwrap_err();

        assert!(matches!(
            error,
            MergeError::SourceSave(CoreError::SameFile(_))
        ));
        assert!(source.exists());
    }
}
