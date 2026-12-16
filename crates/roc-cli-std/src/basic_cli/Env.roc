module [var!, dict!, cwd!, set_cwd!, temp_dir!, exe_path!]

import host.Env
import host.Fs
import host.Sys

var! = |name| match Env.var!(name) {
    Ok(v) => Ok(v)
    Err(_) => Err(VarNotFound)
}

dict! = |{}| {
    var $d = Dict.empty({})
    for (k, v) in Env.all!({}) {
        $d = Dict.insert($d, k, v)
    }
    $d
}

cwd! = |{}| match Env.cwd!({}) {
    Ok(p) => Ok(p)
    Err(_) => Err(CwdUnavailable)
}

set_cwd! = |path| {
    raw = match path {
        { path: p } => p
        p => p
    }
    match Sys.chdir!(raw) {
        Ok({}) => Ok({})
        Err(msg) => Err(SetCwdErr(msg))
    }
}

temp_dir! = |{}| Fs.temp_dir!({})

exe_path! = |{}| match Sys.exe_path!({}) {
    Ok(p) => Ok(p)
    Err(msg) => Err(ExePathErr(msg))
}
