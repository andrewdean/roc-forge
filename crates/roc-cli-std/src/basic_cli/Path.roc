module [from_str, display, with_extension, is_dir!, is_file!, is_sym_link!, list_dir!, read_utf8!, read_bytes!, write_utf8!, write_bytes!, delete_empty!, delete_all!, size!]

import host.Fs
import host.Path

unwrap_path = |p| match p {
    { path: raw } => raw
    raw => raw
}

from_str = |s| { path: s }

display = |p| unwrap_path(p)

with_extension = |p, ext| {
    raw = unwrap_path(p)
    cur_ext = Path.ext(raw)
    base = if cur_ext.is_empty() {
        raw
    } else {
        raw.drop_suffix(".${cur_ext}")
    }
    clean_ext = ext.drop_prefix(".")
    if clean_ext.is_empty() {
        { path: base }
    } else {
        { path: "${base}.${clean_ext}" }
    }
}

is_dir! = |p| {
    raw = unwrap_path(p)
    match Fs.stat!(raw) {
        Ok(st) => Ok(st.is_dir)
        Err(msg) => Err(PathErr(raw, msg))
    }
}

is_file! = |p| {
    raw = unwrap_path(p)
    match Fs.stat!(raw) {
        Ok(st) => Ok(st.is_file)
        Err(msg) => Err(PathErr(raw, msg))
    }
}

is_sym_link! = |p| {
    raw = unwrap_path(p)
    match Fs.stat!(raw) {
        Ok(st) => Ok(st.is_symlink)
        Err(msg) => Err(PathErr(raw, msg))
    }
}

list_dir! = |p| {
    raw = unwrap_path(p)
    match Fs.list_dir!(raw) {
        Ok(names) => {
            var $items = []
            for name in names {
                $items = $items.append({ path: Path.join(raw, name) })
            }
            Ok($items)
        }
        Err(msg) => Err(PathErr(raw, msg))
    }
}

read_utf8! = |p| {
    raw = unwrap_path(p)
    match Fs.read_utf8!(raw) {
        Ok(text) => Ok(text)
        Err(msg) => Err(FileReadErr(raw, Other(msg)))
    }
}

read_bytes! = |p| {
    raw = unwrap_path(p)
    match Fs.read_bytes!(raw) {
        Ok(bytes) => Ok(bytes)
        Err(msg) => Err(FileReadErr(raw, Other(msg)))
    }
}

write_utf8! = |p, content| {
    raw = unwrap_path(p)
    match Fs.write_utf8!(raw, content) {
        Ok({}) => Ok({})
        Err(msg) => Err(FileWriteErr(raw, Other(msg)))
    }
}

write_bytes! = |p, bytes| {
    raw = unwrap_path(p)
    match Fs.write_bytes!(raw, bytes) {
        Ok({}) => Ok({})
        Err(msg) => Err(FileWriteErr(raw, Other(msg)))
    }
}

delete_empty! = |p| {
    raw = unwrap_path(p)
    match Fs.remove_dir!(raw) {
        Ok({}) => Ok({})
        Err(msg) => Err(DirDeleteErr(raw, msg))
    }
}

delete_all! = |p| {
    raw = unwrap_path(p)
    match Fs.remove_dir_all!(raw) {
        Ok({}) => Ok({})
        Err(msg) => Err(DirDeleteErr(raw, msg))
    }
}

size! = |p| {
    raw = unwrap_path(p)
    match Fs.stat!(raw) {
        Ok(st) => Ok(st.size)
        Err(msg) => Err(PathErr(raw, msg))
    }
}
