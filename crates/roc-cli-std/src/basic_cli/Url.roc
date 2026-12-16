module [from_str, to_str, append, append_param, has_query, query_params, path, fragment]

unwrap_url = |u| match u {
    { raw: s } => s
    s => s
}

from_str = |s| { raw: s }

to_str = |u| unwrap_url(u)

has_query = |u| unwrap_url(u).contains("?")

append = |u, segment| {
    raw = unwrap_url(u)
    clean_seg = segment.drop_prefix("/")
    if raw.ends_with("/") {
        { raw: "${raw}${clean_seg}" }
    } else {
        { raw: "${raw}/${clean_seg}" }
    }
}

append_param = |u, key, val| {
    raw = unwrap_url(u)
    sep = if raw.contains("?") { "&" } else { "?" }
    { raw: "${raw}${sep}${key}=${val}" }
}

query_params = |u| {
    raw = unwrap_url(u)
    var $params = Dict.empty({})
    before_frag = match raw.split_on("#") {
        [head, ..] => head
        _ => raw
    }
    match before_frag.split_on("?") {
        [_, qs, ..] => {
            for pair in qs.split_on("&") {
                if !pair.is_empty() {
                    match pair.split_on("=") {
                        [k, v, ..] => {
                            $params = Dict.insert($params, k, v)
                        }
                        [k] => {
                            $params = Dict.insert($params, k, "")
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
    $params
}

path = |u| {
    raw = unwrap_url(u)
    no_frag = match raw.split_on("#") {
        [head, ..] => head
        _ => raw
    }
    no_query = match no_frag.split_on("?") {
        [head, ..] => head
        _ => no_frag
    }
    match no_query.split_on("://") {
        [_, after_scheme, ..] => match after_scheme.split_on("/") {
            [_, .. as segs] => "/${Str.join_with(segs, "/")}"
            _ => "/"
        }
        _ => no_query
    }
}

fragment = |u| {
    raw = unwrap_url(u)
    match raw.split_on("#") {
        [_, frag, ..] => Ok(frag)
        _ => Err(NoFragment)
    }
}
