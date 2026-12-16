module [line!, bytes!]

import host.Stdin

line! = |{}| Stdin.line!({})

bytes! = |{}| Stdin.bytes!({})
