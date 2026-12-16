module [line!, write!]

import host.Stdout

line! = |msg| Stdout.line!(msg)

write! = |msg| Stdout.write!(msg)
