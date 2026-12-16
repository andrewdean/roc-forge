module [new, arg, args, env, envs, clear_envs, current_dir, exec!, exec_exit_code!, exec_output!, status!, output!]

import host.Proc

new = |program| Proc.cmd(program, [])

arg = |cmd, a| {
    program: cmd.program,
    args: cmd.args.append(a),
    cwd: cmd.cwd,
    env: cmd.env,
    inherit_io: cmd.inherit_io,
    clear_envs: cmd.clear_envs,
}

args = |cmd, extra| {
    program: cmd.program,
    args: cmd.args.concat(extra),
    cwd: cmd.cwd,
    env: cmd.env,
    inherit_io: cmd.inherit_io,
    clear_envs: cmd.clear_envs,
}

env = |cmd, key, val| Proc.with_env(cmd, [(key, val)])

envs = |cmd, pairs| Proc.with_env(cmd, pairs)

clear_envs = |cmd| Proc.with_clear_envs(cmd)

current_dir = |cmd, dir| {
    raw = match dir {
        { path: p } => p
        p => p
    }
    Proc.with_cwd(cmd, raw)
}

exec! = |cmd| match Proc.run!(Proc.with_inherit_io(cmd)) {
    Ok(out) => if out.exit_code == 0 {
        Ok({})
    } else {
        Err(ExitCode(out.exit_code))
    }
    Err(msg) => Err(CmdFailed(msg))
}

exec_exit_code! = |cmd| match Proc.run!(Proc.with_inherit_io(cmd)) {
    Ok(out) => Ok(out.exit_code)
    Err(msg) => Err(CmdFailed(msg))
}

status! = |cmd| exec_exit_code!(cmd)

exec_output! = |cmd| match Proc.run!(cmd) {
    Ok(out) => if out.exit_code == 0 {
        Ok({
            stdout_utf8: out.stdout,
            stderr_utf8: out.stderr,
            stdout_bytes: out.stdout.to_utf8(),
            stderr_bytes: out.stderr.to_utf8(),
            exit_code: out.exit_code,
        })
    } else {
        Err(ExitCode(out.exit_code))
    }
    Err(msg) => Err(CmdFailed(msg))
}

output! = |cmd| match Proc.run!(cmd) {
    Ok(out) => Ok({
        stdout_utf8: out.stdout,
        stderr_utf8: out.stderr,
        stdout_bytes: out.stdout.to_utf8(),
        stderr_bytes: out.stderr.to_utf8(),
        exit_code: out.exit_code,
    })
    Err(msg) => Err(CmdFailed(msg))
}
