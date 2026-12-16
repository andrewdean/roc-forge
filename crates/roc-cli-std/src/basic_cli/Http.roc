module [default_request, header, get_utf8!, send!, handle_string_response]

import host.Http

default_request = {
    method: "GET",
    url: "",
    headers: [],
    body: "",
    timeout_ms: 15000,
}

header = |name, value| (name, value)

get_utf8! = |url| match Http.get!(url) {
    Ok(resp) => if resp.status >= 200 and resp.status < 300 {
        Ok(resp.body)
    } else {
        Err(BadStatus(resp.status, resp.body))
    }
    Err(msg) => Err(HttpErr(msg))
}

send! = |req| {
    method_str = match req.method {
        Get => "GET"
        Post => "POST"
        Put => "PUT"
        Delete => "DELETE"
        Patch => "PATCH"
        Head => "HEAD"
        Options => "OPTIONS"
        other => Str.to_str(other)
    }
    base = Http.req(method_str, req.url)
    with_h = Http.with_headers(base, req.headers)
    with_b = Http.with_body(with_h, req.body)
    match Http.request!(with_b) {
        Ok(resp) => Ok({
            status: resp.status,
            headers: resp.headers,
            body: resp.body,
        })
        Err(msg) => Err(HttpErr(msg))
    }
}

handle_string_response = |resp| if resp.status >= 200 and resp.status < 300 {
    Ok(resp.body)
} else {
    Err(BadStatus(resp.status, resp.body))
}
