module [list!, display, to_os_raw]

import host.Args

list! = |{}| Args.all!({})

display = |arg| Str.to_str(arg)

to_os_raw = |arg| Str.to_str(arg)
