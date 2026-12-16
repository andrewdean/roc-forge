module [list!, create!, create_all!, delete_empty!, delete_all!]

import host.Fs
import host.Path

unwrap_path = |p| match p {
    { path: raw } => raw
    raw => raw
}

list! = |dir| {
    p = unwrap_path(dir)
    match Fs.list_dir!(p) {
        Ok(names) => {
            var $full = []
            for name in names {
                $full = $full.append({ path: Path.join(p, name) })
            }
            Ok($full)
        }
        Err(msg) => Err(DirListErr(p, msg))
    }
}

create! = |dir| {
    p = unwrap_path(dir)
    match Fs.create_dir!(p) {
        Ok({}) => Ok({})
        Err(msg) => Err(DirCreateErr(p, msg))
    }
}

create_all! = |dir| {
    p = unwrap_path(dir)
    match Fs.mkdir_all!(p) {
        Ok({}) => Ok({})
        Err(msg) => Err(DirCreateErr(p, msg))
    }
}

delete_empty! = |dir| {
    p = unwrap_path(dir)
    match Fs.remove_dir!(p) {
        Ok({}) => Ok({})
        Err(msg) => Err(DirDeleteErr(p, msg))
    }
}

delete_all! = |dir| {
    p = unwrap_path(dir)
    match Fs.remove_dir_all!(p) {
        Ok({}) => Ok({})
        Err(msg) => Err(DirDeleteErr(p, msg))
    }
}
