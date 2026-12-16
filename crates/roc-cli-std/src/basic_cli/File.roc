module [read_utf8!, read_bytes!, write_utf8!, write_bytes!, delete!, is_file!, is_dir!, is_sym_link!, size!, time_modified!, rename!]

import host.Fs

unwrap_path = |p| match p {
    { path: raw } => raw
    raw => raw
}

read_utf8! = |path| {
    p = unwrap_path(path)
    match Fs.read_utf8!(p) {
        Ok(text) => Ok(text)
        Err(msg) => Err(FileReadErr(p, Other(msg)))
    }
}

read_bytes! = |path| {
    p = unwrap_path(path)
    match Fs.read_bytes!(p) {
        Ok(bytes) => Ok(bytes)
        Err(msg) => Err(FileReadErr(p, Other(msg)))
    }
}

write_utf8! = |content, path| {
    p = unwrap_path(path)
    match Fs.write_utf8!(p, content) {
        Ok({}) => Ok({})
        Err(msg) => Err(FileWriteErr(p, Other(msg)))
    }
}

write_bytes! = |bytes, path| {
    p = unwrap_path(path)
    match Fs.write_bytes!(p, bytes) {
        Ok({}) => Ok({})
        Err(msg) => Err(FileWriteErr(p, Other(msg)))
    }
}

delete! = |path| {
    p = unwrap_path(path)
    match Fs.remove_file!(p) {
        Ok({}) => Ok({})
        Err(msg) => Err(FileDeleteErr(p, Other(msg)))
    }
}

is_file! = |path| {
    p = unwrap_path(path)
    match Fs.stat!(p) {
        Ok(st) => Ok(st.is_file)
        Err(msg) => Err(PathErr(p, msg))
    }
}

is_dir! = |path| {
    p = unwrap_path(path)
    match Fs.stat!(p) {
        Ok(st) => Ok(st.is_dir)
        Err(msg) => Err(PathErr(p, msg))
    }
}

is_sym_link! = |path| {
    p = unwrap_path(path)
    match Fs.stat!(p) {
        Ok(st) => Ok(st.is_symlink)
        Err(msg) => Err(PathErr(p, msg))
    }
}

size! = |path| {
    p = unwrap_path(path)
    match Fs.stat!(p) {
        Ok(st) => Ok(st.size)
        Err(msg) => Err(PathErr(p, msg))
    }
}

time_modified! = |path| {
    p = unwrap_path(path)
    match Fs.stat!(p) {
        Ok(st) => Ok(st.modified_ms)
        Err(msg) => Err(PathErr(p, msg))
    }
}

rename! = |from, to| {
    a = unwrap_path(from)
    b = unwrap_path(to)
    match Fs.rename!(a, b) {
        Ok({}) => Ok({})
        Err(msg) => Err(FileRenameErr(a, b, msg))
    }
}
