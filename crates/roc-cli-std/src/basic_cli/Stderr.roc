module [line!, write!]

import host.Stderr

line! = |msg| Stderr.line!(msg)

write! = |msg| Stderr.write!(msg)
