// Agent runners and prompts: every call to `cohors agent …` lives here.
//
// The runner table (Claude Code, Codex, Gemini CLI, agy), the prompt texts and
// the exact command line for each runner belong to the cohors binary. The
// extension only asks for them and types the returned command into a terminal.
// A hand-back (`cohors handback`, `cohors leftovers`) is read the same way: cohors
// says what to type and where, the extension opens the terminal.
// If the contract changes, this file is the one to adjust:
//
//   cohors agent runners --json
//     {"runners":[{"id","label","bin","available","path","reason","can_link","can_resume"}]}
//   cohors agent prompts --json
//     {"prompts":[{"id","title","summary","needs_repo"}]}
//   cohors agent command <kind> [--runner <id>] [--repo <path>] [--agent <id>]
//                               [--task <id>] [--session <id>]
//     {"command","cwd","runner","label","prompt_file","prompt","linked","session"}
//     `--repo` takes a path or a fleet repository name. `prompt` is the exact
//     text the runner will receive (null for start/resume). `command` is
//     ready to type into a terminal on every platform and must not be built,
//     edited or re-quoted here. On failure: non-zero exit, `Error: <reason>`
//     on stderr.
//
// `cohors agent command` writes the prompt file, links a task to its
// conversation and records the launch itself. It starts nothing: the
// extension types `command` into a terminal, and for anything a repository
// wrote it does so only after showing `prompt` to the user (src/gate.js).

const { CohorsError } = require("./cohors");

// The five launchpad prompts, then the kinds that act on a repository.
const PROMPT_KINDS = ["setup-repo", "declare-flows", "add-agent", "track-tasks", "plan-day"];
const KINDS = [...PROMPT_KINDS, "agent", "task", "start", "resume"];

// The launchpad contract's kebab-case rule for agent and task ids. Checked
// here as well as in cohors: these ids come from a repository's committed
// file, which on a cloned repo is somebody else's text.
const ID_RE = /^[a-z0-9]+(-[a-z0-9]+)*$/;
const SESSION_RE = /^[0-9A-Za-z][0-9A-Za-z._-]{5,127}$/;

const isObj = (v) => !!v && typeof v === "object" && !Array.isArray(v);
const str = (v) => (typeof v === "string" ? v : "");

/** @param {{json: (args: string[], opts?: object) => Promise<any>}} cli */
function create(cli) {
  async function runners() {
    const r = await cli.json(["agent", "runners", "--json"], { timeout: 15000 });
    if (!isObj(r) || !Array.isArray(r.runners)) throw new CohorsError("parse", "cohors agent runners printed an unexpected shape.");
    return r.runners.filter(isObj).map((x) => ({
      id: str(x.id),
      label: str(x.label) || str(x.id),
      bin: str(x.bin),
      available: x.available === true,
      path: str(x.path) || null,
      reason: str(x.reason) || null,
      can_link: x.can_link === true,
      can_resume: x.can_resume === true,
    })).filter((x) => x.id);
  }

  async function prompts() {
    const r = await cli.json(["agent", "prompts", "--json"], { timeout: 15000 });
    if (!isObj(r) || !Array.isArray(r.prompts)) throw new CohorsError("parse", "cohors agent prompts printed an unexpected shape.");
    return r.prompts.filter(isObj).map((x) => ({
      id: str(x.id),
      title: str(x.title) || str(x.id),
      summary: str(x.summary),
      needs_repo: x.needs_repo === true,
    })).filter((x) => x.id);
  }

  // The argument array for `cohors agent command`. Separate from `command`
  // so it can be checked without running anything.
  function commandArgs(kind, opts = {}) {
    if (!KINDS.includes(kind)) throw new CohorsError("failed", `Unknown agent command "${kind}".`);
    const needs = (name) => {
      if (!opts[name]) throw new CohorsError("failed", `cohors agent command ${kind} needs --${name}.`);
    };
    if (kind === "agent") { needs("repo"); needs("agent"); }
    if (kind === "task") { needs("repo"); needs("task"); }
    if (kind === "start") needs("repo");
    if (kind === "resume") { needs("repo"); needs("session"); }
    if (opts.agent && !ID_RE.test(opts.agent)) throw new CohorsError("failed", `Refusing agent id "${opts.agent}": it must be kebab-case.`);
    if (opts.task && !ID_RE.test(opts.task)) throw new CohorsError("failed", `Refusing task id "${opts.task}": it must be kebab-case.`);
    if (opts.session && !SESSION_RE.test(opts.session)) throw new CohorsError("failed", "That does not look like a session id.");

    const args = ["agent", "command", kind];
    for (const flag of ["runner", "repo", "agent", "task", "session"]) {
      if (opts[flag]) args.push(`--${flag}`, String(opts[flag]));
    }
    return args;
  }

  /**
   * Ask cohors for the command that starts (or resumes) an agent session.
   * Returns {command, cwd, runner, label, prompt_file, linked, session}.
   */
  async function command(kind, opts = {}) {
    const r = await cli.json(commandArgs(kind, opts), { timeout: 30000 });
    if (!isObj(r) || !str(r.command) || !str(r.cwd)) {
      throw new CohorsError("parse", "cohors agent command printed an unexpected shape.");
    }
    return {
      command: r.command,
      cwd: r.cwd,
      runner: str(r.runner),
      label: str(r.label) || "cohors agent",
      prompt_file: str(r.prompt_file) || null,
      // The exact text the runner will receive. Older cohors builds do not
      // send it; the gate then reads `prompt_file` instead (src/gate.js).
      prompt: typeof r.prompt === "string" ? r.prompt : null,
      linked: r.linked === true,
      session: str(r.session) || null,
    };
  }

  // The argument array for `cohors handback`. The checkout (`repo` or
  // `repo/worktree`, as cohors prints it) goes after `--`, so whatever it holds
  // can never be read as a flag.
  function handBackArgs(target) {
    const t = String(target || "").trim();
    if (!t) throw new CohorsError("failed", "Hand back needs a checkout to hand back.");
    return ["handback", "--json", "--", t];
  }

  /**
   * Ask cohors how to hand a checkout's work back to the agent that made it
   * (`cohors handback <target> --json`). It starts nothing: it names the folder
   * and the line to type, and the extension opens a terminal there once the
   * user has said yes. Returns
   *   {target, runner, label, session, cwd, runs, request, asks, request_file,
   *    command, copy}
   * `request` is what the agent is asked, built by cohors from counts and the
   * branch name (never a title or a commit message). `command` is typed into a
   * terminal opened IN `cwd` and holds no word of the request: the runner reads
   * it from a file cohors wrote. When `asks` is false the runner cannot be given
   * a first message from the command line, so the user pastes `request` in.
   * On failure: `Error`/`cohors:` text on stderr, which says why nothing can be
   * handed back.
   */
  async function handBack(target) {
    const r = await cli.json(handBackArgs(target), { timeout: 30000 });
    const ok = isObj(r) && str(r.command) && str(r.cwd) && str(r.request) && SESSION_RE.test(str(r.session)) && typeof r.asks === "boolean";
    if (!ok) throw new CohorsError("parse", "cohors handback printed an unexpected shape.");
    // A plan that says it asks the request reads it from a file cohors wrote.
    // Without that file the typed line would reopen the agent with an empty
    // first message while the user was told it would be asked, so refuse it.
    if (r.asks && !str(r.request_file)) {
      throw new CohorsError("failed", "cohors could not save the request for the new terminal, so nothing was opened.");
    }
    return {
      target: str(r.target) || String(target),
      runner: str(r.runner),
      label: str(r.label) || "your agent",
      session: r.session,
      cwd: r.cwd,
      runs: str(r.runs) || str(r.command),
      request: r.request,
      asks: r.asks,
      command: r.command,
      copy: str(r.copy) || r.command,
    };
  }

  /**
   * The checkouts a hand-back can go to: every row of `cohors leftovers --json`
   * whose options include "hand_back" and whose conversation cohors found.
   * `[{target, state, short, session, runner}]`, in cohors's order (most at
   * stake first). Rows of any other shape are dropped.
   */
  async function handBackTargets() {
    const l = await cli.json(["leftovers", "--json"], { timeout: 60000 });
    if (!isObj(l)) throw new CohorsError("parse", "cohors leftovers printed an unexpected shape.");
    const rows = [...(Array.isArray(l.behind) ? l.behind : []), ...(Array.isArray(l.here) ? l.here : [])];
    const out = [];
    for (const row of rows) {
      const rep = isObj(row) && isObj(row.report) ? row.report : null;
      if (!rep || !str(rep.target) || !isObj(rep.session) || !SESSION_RE.test(str(rep.session.id))) continue;
      if (!(Array.isArray(rep.options) ? rep.options : []).some((o) => isObj(o) && o.kind === "hand_back")) continue;
      out.push({ target: rep.target, state: str(rep.state), short: str(row.short), session: rep.session.id, runner: str(rep.session.runner) });
    }
    return out;
  }

  return { runners, prompts, command, commandArgs, handBackArgs, handBack, handBackTargets };
}

module.exports = { create, KINDS, PROMPT_KINDS, ID_RE, SESSION_RE };
