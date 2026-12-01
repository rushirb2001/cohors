// cohors for VS Code: the extension host.
//
// Ships empty. Every number on screen comes from the `cohors` binary
// (src/cohors.js); agent runners and prompts come from `cohors agent`
// (src/agent.js). Nothing about any particular user appears in this file.
//
// The host's job is small: run cohors, hand the JSON to the webview, and turn
// the webview's messages into editor actions (open a folder, open a terminal,
// run a bulk git action where the user can watch it).

const vscode = require("vscode");
const cp = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");

const Cohors = require("./cohors");
const Agent = require("./agent");
const Local = require("./local");
const Gate = require("./gate");
const Devices = require("./devices");

const EXT_DIR = path.join(__dirname, "..");
const INSTALL_URL = "https://github.com/rushirb2001/cohors#install";

let ctx = null;
let panel = null, timer = null;
const sides = new Map();   // pane name -> its view, for each sidebar pane VS Code has opened
let refreshing = false, lastRefresh = 0, lastData = null;
let pendingReveal = null;   // a page/repo to show once the webview is ready

const cfg = () => vscode.workspace.getConfiguration("cohors");
// What the extension ran and what came back, in the Output panel under
// "cohors". When the dashboard shows something unexpected, this says which
// cohors binary is in use and what each command returned.
const output = vscode.window.createOutputChannel("cohors", { log: true });

const cli = Cohors.create(() => ({
  binaryPath: cfg().get("binaryPath", ""),
  roots: cfg().get("roots", []),
  // With no roots configured, cohors looks around the folder it is run in.
  // Only a TRUSTED workspace may be that folder. Otherwise merely opening a
  // folder would add it (and its neighbours) to the fleet, and a later "Fetch
  // all" would run git inside a repository the user never chose to trust:
  // git obeys that repository's own config (its ssh command, its helpers).
  // The same reason `cohors.roots` is ignored in an untrusted workspace.
  cwd: vscode.workspace.isTrusted ? (workspaceFolders()[0] || "") : "",
}), { log: (line) => output.info(line) });
const agent = Agent.create(cli);

const workspaceFolders = () => (vscode.workspace.workspaceFolders || []).map((f) => f.uri.fsPath);
// To the dashboard tab, and (for the two things it shows) to the sidebar.
const post = (m) => {
  if (panel) panel.webview.postMessage(m);
  if (m.type === "data" || m.type === "busy") {
    for (const view of sides.values()) view.webview.postMessage(m);
  }
  if (m.type === "data") labelPanes();
};
const fail = (e) => vscode.window.showErrorMessage(`cohors: ${(e && e.message) || e}`);

/* ───────── data ───────── */

// Runners and prompts change only when something is installed, so they are
// asked for once and again on "Detect again" or a settings change.
let agentInfo = null;
async function loadAgentInfo() {
  if (agentInfo) return agentInfo;
  try {
    const [runners, prompts] = await Promise.all([agent.runners(), agent.prompts()]);
    agentInfo = { runners, prompts, error: null };
  } catch (e) {
    const info = {
      runners: [], prompts: [],
      error: e.kind === "unsupported"
        ? "This version of cohors has no `cohors agent` command, so agent setup is unavailable. Update cohors, then choose Detect again."
        : `cohors could not list agent runners: ${e.message}`,
    };
    if (e.kind === "missing") return info;   // do not cache: the binary may appear
    agentInfo = info;
  }
  return agentInfo;
}

let versionCache = null;
async function binaryVersion(binPath) {
  if (versionCache && versionCache.path === binPath) return versionCache.version;
  versionCache = { path: binPath, version: await cli.version() };
  return versionCache.version;
}

async function collect() {
  const base = baseState();

  const bin = await cli.locate();
  if (!bin.path) {
    lastData = { ...base, status: "missing", problem: { message: bin.reason, configured: !!bin.configured } };
    return lastData;
  }

  let overview, launchpad;
  try {
    [overview, launchpad] = await Promise.all([cli.overview(), cli.launchpad()]);
  } catch (e) {
    lastData = {
      ...base,
      status: e.kind === "missing" ? "missing" : "error",
      binary: { path: bin.path },
      problem: { message: e.message, detail: e.stderr || "", kind: e.kind || "failed", configured: !!bin.configured },
    };
    return lastData;
  }
  // One-off reads carry no suggestions or update news: keep the stream's last.
  return assemble(base, bin, overview, launchpad, lastSuggestions, lastUpdate);
}

// The state the webviews draw, from one reading of the fleet (a one-off
// `overview` + `launchpad`, or a `cohors watch` line). `update` is a newer
// cohors as the stream reports it ({version, notice, detail}), or null.
async function assemble(base, bin, overview, launchpad, suggestions, update) {
  const [info, version] = await Promise.all([loadAgentInfo(), binaryVersion(bin.path)]);

  // Machine-local extras, only for repositories that opted in with a
  // launchpad file (see src/local.js for why the gate is at the read).
  const pathOf = new Map(overview.repos.map((r) => [r.id, r.path]));
  const threads = {}, sessions = {};
  for (const entry of launchpad.repos) {
    const p = pathOf.get(entry.id);
    if (!entry.configured || !p || !path.isAbsolute(p)) continue;
    const t = Local.readThreads(p);
    if (Object.keys(t).length) threads[entry.id] = t;
    const s = Local.claudeSessions(p, 5);
    if (s.length) sessions[entry.id] = s;
  }

  lastData = {
    ...base, status: "ok",
    binary: { path: bin.path, version },
    overview, launchpad,
    // null: this cohors cannot suggest (no `cohors watch`), so the pane says so.
    suggestions: suggestions || null,
    update: update || null,
    agent: info,
    local: { threads, sessions },
  };
  return lastData;
}

const baseState = () => ({
  generatedAt: Math.floor(Date.now() / 1000),
  home: os.homedir(),
  here: workspaceFolders(),
  trusted: vscode.workspace.isTrusted,
  rootsSetting: cfg().get("roots", []),
});

async function refresh(force) {
  if (refreshing) return;
  if (!force && Date.now() - lastRefresh < 3000) return;
  refreshing = true;
  post({ type: "busy", on: true });
  const began = Date.now();
  try {
    let state = await collect();
    // A stream line that landed while this read ran is newer: keep it.
    if (lineState && lineAt > began) state = lastData = lineState;
    output.info(state.status === "ok"
      ? `read ${state.overview.repos.length} repositories under ${(state.overview.roots || []).join(", ") || "the configured roots"}`
      : `could not read the fleet: ${(state.problem && state.problem.message) || state.status}`);
    post({ type: "data", state });
  } catch (e) {
    lastData = {
      generatedAt: Math.floor(Date.now() / 1000), home: os.homedir(), here: workspaceFolders(),
      trusted: vscode.workspace.isTrusted, rootsSetting: cfg().get("roots", []),
      status: "error", problem: { message: String((e && e.message) || e), detail: "", kind: "failed" },
    };
    post({ type: "data", state: lastData });
  } finally {
    refreshing = false;
    lastRefresh = Date.now();
    post({ type: "busy", on: false });
  }
}

// The fallback when there is no live stream (a cohors older than `cohors
// watch`, or while it restarts): read the fleet every `refreshSeconds`.
function armTimer() {
  clearInterval(timer);
  const s = cfg().get("refreshSeconds", 30);
  // `active`, not `visible`: a tab in a split you are not looking at costs nothing.
  if (s > 0) timer = setInterval(() => { if (!streamLive && ((panel && panel.active) || [...sides.values()].some((v) => v.visible))) refresh(); }, Math.max(5, s) * 1000);
}

// One write can fire several watcher events, and a git operation touches HEAD
// and the index together. Coalesce them into one refresh. With the stream
// live, cohors itself reports the change; nothing to do.
let nudgeTimer = null;
function nudge(delay) {
  if (streamLive) return;
  clearTimeout(nudgeTimer);
  nudgeTimer = setTimeout(() => refresh(true), delay || 300);
}

/* ───────── live stream ───────── */

// While a cohors view is visible, one `cohors watch --json` runs and every
// line it prints (one per change of the fleet) redraws the views at once:
// a commit, a fetch, a dirty file, a new repository, a launchpad task. A
// cohors without `watch` is remembered and polled instead. A stream that
// stops is started again, waiting longer each time; polling covers the gap.
let stream = null;              // the running `cohors watch`, or null
let streamLive = false;         // it has printed since it started
let streamFailures = 0;
let streamRetry = null, streamIdle = null;
let lastSuggestions = null;     // from the last line, for one-off reads
let lastUpdate = null;          // a newer cohors, from the last line
let lineState = null, lineAt = 0;   // the state drawn from the last line, and when
const noWatch = new Set();      // binaries without `cohors watch`
const viewsVisible = () => !!(panel && panel.visible) || [...sides.values()].some((v) => v.visible);

async function startStream() {
  clearTimeout(streamIdle); streamIdle = null;
  if (stream || streamRetry || !viewsVisible()) return;
  const bin = await cli.locate();
  if (!bin.path || noWatch.has(bin.path) || stream) return;
  const handle = { stopped: false };
  stream = handle;
  try {
    handle.child = await cli.watch({
      onLine: (line) => {
        if (stream !== handle) return;
        streamLive = true;
        streamFailures = 0;
        lastSuggestions = line.suggestions;
        lastUpdate = line.update;
        // Draw it; one-off reads of the same moment are now redundant.
        assemble(baseState(), bin, line.overview, line.launchpad, line.suggestions, line.update)
          .then((state) => { lineState = state; lineAt = Date.now(); post({ type: "data", state }); })
          .catch((e) => output.error(`could not draw a watch line: ${e.message}`));
      },
      onExit: (info) => {
        if (stream === handle) { stream = null; streamLive = false; }
        if (info.unsupported) {
          noWatch.add(info.path);
          output.info(`${info.path} has no \`cohors watch\`; reading the fleet every ${cfg().get("refreshSeconds", 30)} seconds instead`);
          return;
        }
        if (handle.stopped || !viewsVisible()) return;
        streamFailures += 1;
        const wait = Math.min(30000, 1000 * 2 ** Math.min(streamFailures - 1, 5));
        output.warn(`cohors watch stopped${info.stderr ? `: ${info.stderr.split("\n")[0]}` : ""}; starting it again in ${wait / 1000}s`);
        streamRetry = setTimeout(() => { streamRetry = null; startStream(); }, wait);
      },
    });
  } catch (e) {
    if (stream === handle) stream = null;
    output.warn(`could not start cohors watch: ${e.message}`);
  }
}

function stopStream() {
  clearTimeout(streamRetry); streamRetry = null;
  clearTimeout(streamIdle); streamIdle = null;
  const handle = stream;
  stream = null; streamLive = false;
  if (handle) {
    handle.stopped = true;
    if (handle.child) handle.child.stop();
  }
}

// A view was shown or hidden: run the stream while any is visible, and stop
// it a minute after the last one went away (a quick tab switch keeps it).
function viewsChanged() {
  if (viewsVisible()) return void startStream();
  if (stream && !streamIdle) streamIdle = setTimeout(() => { streamIdle = null; if (!viewsVisible()) stopStream(); }, 60000);
}

const repoById = (id) => (lastData && lastData.overview && lastData.overview.repos.find((r) => r.id === id)) || null;
const entryById = (id) => (lastData && lastData.launchpad && lastData.launchpad.repos.find((e) => e.id === id)) || null;

// A repository the webview named, with a real directory behind it. The
// webview only ever sends ids, so no message can point the host at an
// arbitrary path.
// A repository the board names (focus items carry a name), with a real
// directory behind it.
function repoNamed(name) {
  const r = lastData && lastData.overview && lastData.overview.repos.find((x) => x.name === name);
  return r ? repoWithPath(r.id) : null;
}

function repoWithPath(id) {
  const repo = repoById(id);
  if (!repo || !repo.path || !path.isAbsolute(repo.path)) return null;
  return repo;
}

/* ───────── terminals ───────── */

// A plain shell terminal: used for agent sessions (the command string comes
// from `cohors agent command`) and for a repository's own flows.
function terminal(cwd, text, name) {
  const t = vscode.window.createTerminal({ name: name || "cohors", cwd });
  if (text) t.sendText(text);
  t.show(false);
  return t;
}

// How a command line is SHOWN. The process itself is started with the
// argument array, so this quoting is for the reader only.
const shellWord = (a) => (/^[A-Za-z0-9_\-./:=@~]+$/.test(a) ? a : `'${String(a).replace(/'/g, "'\\''")}'`);
function shown(bin, args) {
  return [path.basename(bin), ...args].map(shellWord).join(" ");
}

// Run cohors where the user can watch it: a terminal whose "shell" is the
// cohors process itself. No shell is involved, so nothing is quoted or
// expanded, and the first line shows exactly what is running.
function runVisible(name, bin, args) {
  const write = new vscode.EventEmitter();
  const close = new vscode.EventEmitter();
  let child = null, done = false;
  const out = (chunk) => write.fire(String(chunk).replace(/\r?\n/g, "\r\n"));
  const dim = (s) => `\x1b[2m${s}\x1b[0m`;

  const pty = {
    onDidWrite: write.event,
    onDidClose: close.event,
    open() {
      out(`${dim("$ " + shown(bin, args))}\n\n`);
      try {
        child = cp.spawn(bin, args, { windowsHide: true });
      } catch (e) {
        done = true;
        out(`Could not start cohors: ${e.message}\n${dim("Press any key to close this terminal.")}\n`);
        return;
      }
      child.stdout.setEncoding("utf8");
      child.stderr.setEncoding("utf8");
      child.stdout.on("data", out);
      child.stderr.on("data", out);
      child.on("error", (e) => {
        done = true;
        out(`\nCould not start cohors: ${e.message}\n${dim("Press any key to close this terminal.")}\n`);
      });
      child.on("close", (code, signal) => {
        if (done) return;
        done = true;
        const how = signal ? `cohors was stopped (${signal}).` : code === 0 ? "Done." : `cohors exited with code ${code}.`;
        out(`\n${dim(how + " Press any key to close this terminal.")}\n`);
        nudge(500);   // the fleet just changed
      });
    },
    close() { if (child && !done) child.kill(); },
    handleInput(data) {
      if (done) return void close.fire(0);
      if (data === "\x03" && child) child.kill("SIGINT");
    },
  };
  const t = vscode.window.createTerminal({ name, pty });
  t.show(false);
  return t;
}

/* ───────── bulk git actions ───────── */

const VERB_INFO = {
  fetch:  { title: "Fetch",  detail: "Runs git fetch. It never touches your working tree.", confirm: false },
  pull:   { title: "Pull",   detail: "Runs git pull --ff-only. It never merges and never loses work.", confirm: true },
  push:   { title: "Push",   detail: "Runs git push. It never force-pushes. A branch with no upstream is published.", confirm: true },
  commit: { title: "Commit", detail: "Stages everything (git add -A) and commits with one message in each repository.", confirm: true },
  stash:  { title: "Stash",  detail: "Runs git stash push for tracked changes.", confirm: true },
  remove_worktree: { title: "Remove worktrees", detail: "Runs git worktree remove on each linked worktree that holds nothing which is not already on a remote. Never forced. Every other worktree is left alone, and a removed one's branch stays.", confirm: true },
  run:    { title: "Run a command", detail: "Runs one shell command in each selected repository's folder, at most two minutes in each. It can change whatever the command changes.", confirm: true },
};

function describe(selector) {
  if (selector.all) return "every repository";
  if (selector.ids.length === 1) {
    const r = repoById(selector.ids[0]);
    return r ? r.name : "1 repository";
  }
  return `${selector.ids.length} repositories`;
}

async function runVerb(verb, selector, opts = {}) {
  const info = VERB_INFO[verb];
  if (!info) return;
  if (!selector.all && !(selector.ids || []).length) {
    return void vscode.window.showInformationMessage("cohors: select at least one repository first.");
  }
  const bin = await cli.locate();
  if (!bin.path) return void fail(new Error(bin.reason));

  const where = describe(selector);
  const many = selector.all ? "all" : selector.ids.length;
  let dryRun = !!opts.dryRun;
  let message, command;

  if (verb === "commit") {
    message = await vscode.window.showInputBox({
      title: `Commit in ${where}`,
      prompt: "Commit message, used in every selected repository",
      validateInput: (v) => (v.trim() ? null : "A commit needs a message."),
    });
    if (!message) return;
  }
  if (verb === "run") {
    // A command run in every selected repository runs their code too (a
    // `make`, an `npm test`), and this window's trust says nothing about
    // them: so `run` passes the same gate as a repository's flows
    // (src/gate.js). Trust first, before the user types anything; then only
    // a command that reads exactly as it runs.
    const closed = gate.command();
    if (closed) return void refused(closed);
    command = await vscode.window.showInputBox({
      title: `Run a command in ${where}`,
      prompt: "A shell command, run in each repository's folder. You are asked again before it runs.",
      placeHolder: "npm test",
      validateInput: (v) => { const bad = Gate.unsafeRun(v); return bad ? `cohors will not run this: ${bad}.` : null; },
    });
    if (!command) return;
    const refusal = gate.command(command);
    if (refusal) return void refused(refusal);
  }
  if (info.confirm && !dryRun) {
    // A command is shown JSON-quoted, as a flow is: every character visible
    // and delimited, and that same string is what is sent.
    const question = verb === "run" ? `Run ${JSON.stringify(command)} in ${where}?` : `${info.title} ${where}?`;
    const go = verb === "run" ? `Run in ${many}` : `${info.title} ${many}`;
    const preview = "Preview (dry run)";
    const pick = await vscode.window.showWarningMessage(
      question,
      { modal: true, detail: `${info.detail}\n\nIt runs in a terminal, so you can see exactly what happens. Preview lists the repositories without changing anything.` },
      go, preview);
    if (!pick) return;
    dryRun = pick === preview;
    // Trust may have been withdrawn while the question was on screen.
    if (verb === "run" && !dryRun) {
      const late = gate.command(command);
      if (late) return void refused(late);
    }
  }

  let args;
  try { args = cli.actionArgs(verb, selector, { dryRun, message, command }); }
  catch (e) { return void fail(e); }
  runVisible(`cohors ${verb}${dryRun ? " (dry run)" : ""}`, bin.path, args);
}

// "Act on selected": a native picker over the five verbs.
async function actOn(ids) {
  if (!ids.length) return void vscode.window.showInformationMessage("cohors: select at least one repository first.");
  const selector = { ids };
  const pick = await vscode.window.showQuickPick(
    Cohors.VERBS.map((v) => ({ label: VERB_INFO[v].title, detail: VERB_INFO[v].detail, verb: v })),
    { title: `Act on ${describe(selector)}`, placeHolder: "Choose what to run. Anything that changes a repository asks first." });
  if (pick) await runVerb(pick.verb, selector);
}

/* ───────── suggestions ───────── */

// A suggestion the user picked in the sidebar. The webview names it by its
// place in the list and its command; the host acts on its own copy, so a
// message can never smuggle in a command or a path. A resume reopens the
// conversation in a terminal through `cohors agent command resume`; any
// other suggestion is typed into a terminal for the user to read and run
// (Enter), or copied.
async function actOnSuggestion(m) {
  const list = (lastData && lastData.suggestions) || [];
  const s = list[Number(m.index)];
  if (!s || s.command !== m.command) return void fail(new Error("that suggestion has changed; choose it again."));
  if (m.act === "copy") {
    await vscode.env.clipboard.writeText(s.command);
    vscode.window.setStatusBarMessage("cohors: command copied", 2500);
    return void post({ type: "toast", text: "Command copied" });
  }
  if (m.act === "resume" && s.kind === "resume" && s.session) {
    const repo = repoWithPath(s.session.repo);
    if (!repo) return void fail(new Error("that conversation's repository is not in the fleet any more."));
    return launch("resume", { repo: repo.path, session: s.session.id, runner: s.session.runner });
  }
  // Hand the work this conversation made back to it, with what it left to
  // finish as the first message. cohors says where that work is.
  if (m.act === "handback" && s.kind === "resume" && s.session) {
    let found;
    try { found = await handBackTargetFor(s.session.id); }
    catch (e) { return void fail(e); }
    if (!found) {
      return void vscode.window.showInformationMessage(
        "cohors: nothing to hand back. That conversation left no unfinished work in a worktree; use Resume to carry on with it.");
    }
    return handBack(found.target);
  }
  if (m.act !== "run") return;
  // Anything that starts an agent goes through the gate (src/gate.js): a
  // task's title and notes are the repository's text and become the agent's
  // instructions, so they are shown, in a trusted window, before anything
  // runs. A focus item on a task becomes exactly that gated task launch.
  const args = Array.isArray(s.args) ? s.args : [];
  if (args[0] === "agent") {
    if (s.kind === "focus" && args.length >= 4 && args[2] === "-r") {
      const repo = repoWithPath(s.repo) || repoNamed(args[3]);
      if (!repo) return void fail(new Error("that task's repository is not in the fleet any more."));
      return runTask(repo, args[1]);
    }
    return void fail(new Error("start agents from the Tasks view, or with the Resume button."));
  }
  const bin = await cli.locate();
  if (!bin.path) return void fail(new Error(bin.reason));
  // The command names `cohors`: with a binary set in the settings, name that,
  // and add the roots and config the views were read with (global flags may
  // come anywhere), so it acts on the fleet the user is looking at.
  let text = s.command;
  if (text.startsWith("cohors ")) {
    const extra = cli.globalArgs().map(shellWord).join(" ");
    text = (bin.configured ? shellWord(bin.path) : "cohors") + text.slice("cohors".length) + (extra ? ` ${extra}` : "");
  }
  // In the repository it concerns, else the home folder.
  const repo = s.repo ? repoWithPath(s.repo) : null;
  const cwd = repo ? repo.path : os.homedir();
  const t = vscode.window.createTerminal({ name: "cohors: suggestion", cwd });
  t.sendText(text, false);   // typed, not run: Enter is the user's
  t.show(false);
}

/* ───────── opening repositories ───────── */

// A repo's workspace file is the intended way in when it has one: it carries
// the folder layout and settings that opening the bare folder throws away.
function openTarget(repoPath) {
  try {
    const hit = fs.readdirSync(repoPath).find((n) => n.endsWith(".code-workspace"));
    return hit ? path.join(repoPath, hit) : repoPath;
  } catch { return repoPath; }
}

function openRepo(repoPath, newWindow) {
  return vscode.commands.executeCommand(
    "vscode.openFolder", vscode.Uri.file(openTarget(repoPath)), { forceNewWindow: !!newWindow });
}

/* ───────── agents ───────── */

// The full text of a prompt awaiting approval, as a read-only document. It
// is served from memory, so what is read is exactly the text that was
// resolved and will be approved, not whatever is on disk a moment later.
const PROMPT_SCHEME = "cohors-prompt";
const promptTexts = new Map();   // uri path -> text
let promptCounter = 0;
const promptProvider = { provideTextDocumentContent: (uri) => promptTexts.get(uri.path) || "" };

async function showPromptText(prompt) {
  const name = path.basename(prompt.file || "prompt.md").replace(/[^A-Za-z0-9._-]/g, "_");
  const uri = vscode.Uri.from({ scheme: PROMPT_SCHEME, path: `/${++promptCounter}/${name}` });
  promptTexts.set(uri.path, prompt.text);
  if (promptTexts.size > 20) promptTexts.delete(promptTexts.keys().next().value);
  const doc = await vscode.workspace.openTextDocument(uri);
  await vscode.window.showTextDocument(doc, { preview: true });
}

// How the gate asks. A flow is a yes or no. For an agent or a task the
// dialog shows the start of the prompt and offers the whole of it; choosing
// that opens it read-only and asks again without covering it.
async function confirmWithUser({ message, detail, action, prompt }) {
  if (!prompt) return (await vscode.window.showWarningMessage(message, { modal: true, detail }, action)) === action;
  const SHOW = "Show full prompt";
  const pick = await vscode.window.showWarningMessage(message, { modal: true, detail }, action, SHOW);
  if (pick === action) return true;
  if (pick !== SHOW) return false;
  await showPromptText(prompt);
  return (await vscode.window.showInformationMessage(message, action, "Cancel")) === action;
}

// Anything a repository supplies (a flow's command line, a declared agent's
// prompt, a task's text) passes through this gate: the window must be
// trusted, and the user must have been shown what actually runs, and where.
// Approvals live in memory for this session only. See src/gate.js.
const gate = Gate.create({
  isTrusted: () => vscode.workspace.isTrusted,
  confirm: confirmWithUser,
});

// Report why the gate said no. A declined prompt needs no second message.
function refused(result) {
  if (result.reason === "declined") return;
  vscode.window.showWarningMessage(`cohors: ${result.message}`);
}

const runnerLabel = (id) => {
  const r = id && agentInfo && agentInfo.runners.find((x) => x.id === id);
  return r ? r.label : "";
};

// cohors's own launches: its shipped prompts (setup-repo, plan-day, …),
// starting work in a repository, resuming a session. Ask cohors for the
// command, open a terminal where it says, and type the command exactly as
// returned. Nothing a repository wrote is involved, so there is no gate; a
// repository's agents and tasks go through `launchDeclared` instead.
async function launch(kind, opts) {
  if (kind === "agent" || kind === "task") throw new Error("declared agents and tasks must go through the gate");
  try {
    const r = await agent.command(kind, opts);
    terminal(r.cwd, r.command, r.label);
    nudge(1500);   // the launch is recorded
  } catch (e) { fail(e); }
}

// A repository's declared agent or task: resolve, show, run (src/gate.js).
// cohors is asked for the launch first (that writes the prompt and starts
// nothing); the user is shown the text in that answer; and the command from
// that same answer is what is typed. Nothing is resolved twice.
async function launchDeclared(kind, opts) {
  try {
    const result = await gate.launch({
      repo: opts.repo,
      kind,
      resolve: () => agent.command(kind, opts),
      readFile: (file) => fs.readFileSync(file, "utf8"),
      runnerLabel,
      run: (plan) => {
        terminal(plan.cwd, plan.command, plan.label);
        nudge(1500);   // a task may now be linked to its conversation
      },
    });
    if (!result.ok) refused(result);
  } catch (e) { fail(e); }
}

const pendingDir = () => ctx.globalStorageUri.fsPath;

// Open the repository in its own window and start working there. A new
// window has its own extension host, so the intent is left on disk for it to
// claim (see src/local.js).
async function startIn(id, runner) {
  const repo = repoWithPath(id);
  if (!repo) return;
  const open = workspaceFolders().some((h) => h === repo.path || h.startsWith(repo.path + path.sep));
  if (open) return launch("start", { repo: repo.path, runner });
  try { Local.queuePending(pendingDir(), repo.path, { kind: "start", runner: runner || null }); }
  catch (e) { console.error("cohors: could not queue the pending action", e); }
  await openRepo(repo.path, true);
}

// Every flow is a command line the repository's author wrote, whether it was
// declared in the launchpad file or detected from a manifest. None runs
// without trust and without having been shown (src/gate.js).
async function runFlow(id, flowId) {
  const repo = repoWithPath(id), entry = entryById(id);
  if (!repo || !entry) return;
  const result = await gate.flow({ repo, entry, flowId, run: terminal });
  if (!result.ok) refused(result);
}

// A repository's declared agent, through the gate.
function runAgent(id, agentId, runner) {
  const repo = repoWithPath(id);
  if (!repo) return undefined;
  return launchDeclared("agent", { repo: repo.path, agent: String(agentId || ""), runner });
}

// A repository's task, through the gate.
function runTask(repo, taskId, runner) {
  return launchDeclared("task", { repo: repo.path, task: String(taskId || ""), runner });
}

// For the command palette, where there is no picker on screen: choose a
// runner only when there is a real choice to make.
async function pickRunner() {
  const info = await loadAgentInfo();
  if (info.error) { fail(new Error(info.error)); return undefined; }
  const usable = info.runners.filter((r) => r.available);
  if (!usable.length) {
    fail(new Error(`no agent runner is installed. Looked for: ${info.runners.map((r) => r.bin).join(", ")}.`));
    return undefined;
  }
  if (usable.length === 1) return usable[0].id;
  const pick = await vscode.window.showQuickPick(info.runners.map((r) => ({
    label: `${r.available ? "$(pass)" : "$(circle-slash)"} ${r.label}`,
    description: r.available ? (r.path || r.bin) : (r.reason || "not installed"),
    runner: r,
  })), { title: "Run with which agent?" });
  if (!pick) return undefined;
  if (!pick.runner.available) {
    fail(new Error(`${pick.runner.label} is unavailable. ${pick.runner.reason || ""}`));
    return undefined;
  }
  return pick.runner.id;
}

/* ───────── hand it back ───────── */

// Work an agent left unfinished goes back to the agent that made it: its own
// conversation is reopened in a terminal at the worktree, and asked to finish.
// cohors decides everything about it (`cohors handback <target> --json`: the
// folder, the line to type, and what the agent is asked, built from counts and
// the branch name only). This side shows that, asks once, and opens an
// integrated terminal in the folder, typing the line exactly as returned. The
// request is never on that line: the runner reads it from a file cohors wrote,
// so nothing in it can be read by the shell. Nothing here is a repository's
// text, so it needs no gate; the confirmation is the user's yes.
async function handBack(target) {
  let plan;
  try { plan = await agent.handBack(target); }
  catch (e) { return void fail(e); }

  // What the user is told before saying yes: where, what runs, what is asked.
  const lines = [
    `Opens in: a new terminal in VS Code, in ${plan.cwd}`,
    `Runs: ${plan.runs}`,
    `Asks it to: ${plan.request}`,
  ];
  if (!plan.asks) {
    lines.push("", `${plan.label} cannot be given a first message from the command line, so cohors reopens the conversation and copies the request to your clipboard: paste it in.`);
  }
  const GO = "Hand back";
  const pick = await vscode.window.showWarningMessage(
    `Hand ${plan.target} back to ${plan.label}?`, { modal: true, detail: lines.join("\n") }, GO);
  if (pick !== GO) return;

  terminal(plan.cwd, plan.command, `Hand back: ${plan.target}`);
  if (!plan.asks) {
    await vscode.env.clipboard.writeText(plan.request);
    vscode.window.showInformationMessage(`cohors: ${plan.label} is open. The request is on your clipboard: paste it as the first message.`);
  }
  nudge(1500);   // the launch is recorded, and the work will change
}

// The checkout a conversation's work is in, by the id of the conversation:
// the same rows `cohors leftovers` lists, so what is offered here is what the
// terminal's screen offers. `null` when the conversation left nothing to hand
// back.
async function handBackTargetFor(sessionId) {
  const targets = await agent.handBackTargets();
  return targets.find((t) => t.session === sessionId) || null;
}

// The command palette's "cohors: Hand work back to the agent that made it". It
// takes an optional `{ target }` (or the target as a string) so another
// command can hand a given checkout back; without one it lists what can be.
async function handBackCommand(arg) {
  const given = typeof arg === "string" ? arg : arg && typeof arg === "object" ? arg.target : "";
  if (typeof given === "string" && given.trim()) return handBack(given.trim());
  let targets;
  try { targets = await agent.handBackTargets(); }
  catch (e) { return void fail(e); }
  if (!targets.length) {
    return void vscode.window.showInformationMessage(
      "cohors: nothing to hand back. No unfinished work has an agent conversation on this machine.");
  }
  const pick = await vscode.window.showQuickPick(
    targets.map((t) => ({ label: t.target, description: t.short, detail: t.state, target: t.target })),
    { title: "Hand back to the agent that made it", placeHolder: "Choose the work to hand back. You see what it will ask before anything opens." });
  if (pick) await handBack(pick.target);
}

/* ───────── webview ───────── */

// `script` is the page's own script: main.js for the dashboard tab, side.js
// for the sidebar. Both draw with view.js and share one stylesheet.
function html(webview, script = "main.js", bodyClass = "", part = "") {
  const nonce = [...Array(32)].map(() => Math.floor(Math.random() * 36).toString(36)).join("");
  const u = (f) => webview.asWebviewUri(vscode.Uri.file(path.join(EXT_DIR, "media", f)));
  return `<!DOCTYPE html><html lang="en"><head><meta charset="UTF-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src ${webview.cspSource} 'unsafe-inline'; font-src ${webview.cspSource}; img-src ${webview.cspSource}; script-src 'nonce-${nonce}';">
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>@font-face{font-family:"codicon";src:url("${u("codicon.ttf")}") format("truetype");}</style>
<link rel="stylesheet" href="${u("codicon.css")}">
<link rel="stylesheet" href="${u("main.css")}">
<title>cohors</title></head>
<body class="${bodyClass}"${part ? ` data-part="${part}"` : ""}><div id="app"></div>
<script nonce="${nonce}" src="${u("view.js")}"></script>
<script nonce="${nonce}" src="${u(script)}"></script></body></html>`;
}

// `reveal` is optional: { page, repo } to land on.
function show(reveal) {
  if (reveal && typeof reveal === "object" && (reveal.page || reveal.repo)) pendingReveal = reveal;
  if (panel) {
    panel.reveal(vscode.ViewColumn.One);
    if (pendingReveal) { post({ type: "reveal", ...pendingReveal }); pendingReveal = null; }
    return void refresh(true);
  }
  panel = vscode.window.createWebviewPanel("cohors", "cohors", vscode.ViewColumn.One, {
    enableScripts: true,
    retainContextWhenHidden: true,
    localResourceRoots: [vscode.Uri.file(path.join(EXT_DIR, "media"))],
  });
  panel.iconPath = {
    light: vscode.Uri.file(path.join(EXT_DIR, "media", "cohors-light.svg")),
    dark: vscode.Uri.file(path.join(EXT_DIR, "media", "cohors-dark.svg")),
  };
  panel.webview.html = html(panel.webview);
  panel.onDidDispose(() => { panel = null; clearInterval(timer); viewsChanged(); });
  panel.onDidChangeViewState((e) => {
    viewsChanged();
    if (!streamLive && e.webviewPanel.active && Date.now() - lastRefresh > 30000) refresh();
  });
  panel.webview.onDidReceiveMessage((m) => onMessage(m).catch(fail));
  armTimer();
  startStream();
}

async function onMessage(m) {
  if (!m || typeof m.type !== "string") return;
  switch (m.type) {
    case "ready":
      output.info("dashboard: ready");
      if (lastData) post({ type: "data", state: lastData });
      if (pendingReveal) { post({ type: "reveal", ...pendingReveal }); pendingReveal = null; }
      return refresh(true);
    case "refresh":
      return refresh(true);
    case "redetect":
      cli.reset(); agentInfo = null; versionCache = null;
      stopStream(); noWatch.clear();
      startStream();
      return refresh(true);

    /* repositories */
    case "open": {
      const repo = repoWithPath(m.id);
      return repo ? openRepo(repo.path, m.newWindow) : undefined;
    }
    case "terminal": {
      const repo = repoWithPath(m.id);
      return repo ? void terminal(repo.path, "", repo.name) : undefined;
    }
    case "repoDetail": {
      // A repository's panel opened (or the repository changed while it is
      // open): its changed files, branches, stashes, commits and GitHub
      // state, from `cohors show`. Named by id, run on the path cohors gave.
      const repo = repoWithPath(m.id);
      if (!repo) return void post({ type: "repo-detail", id: String(m.id), error: "That repository is not in the fleet any more." });
      try { post({ type: "repo-detail", id: repo.id, data: await cli.show(repo.path) }); }
      catch (e) { post({ type: "repo-detail", id: repo.id, error: e.message }); }
      return;
    }
    case "verb":
      return runVerb(String(m.verb), m.all ? { all: true } : { ids: (m.ids || []).map(String) });
    case "act":
      return actOn((m.ids || []).map(String));
    case "flow":
      return runFlow(m.id, m.flow);
    case "link": {
      // Only a link this repository actually declared, and only over http(s).
      const entry = entryById(m.id);
      const link = entry && ((entry.contribution || {}).links || []).find((l) => l.url === m.url);
      if (!link || !/^https?:\/\//i.test(link.url)) return;
      return vscode.env.openExternal(vscode.Uri.parse(link.url));
    }
    case "openAgentFile": {
      const repo = repoWithPath(m.id), entry = entryById(m.id);
      const decl = entry && ((entry.contribution || {}).agents || []).find((a) => a.id === m.agent);
      const file = repo && decl && Local.resolveInside(repo.path, decl.file, ".cohors");
      if (!file || !Local.exists(file)) return void fail(new Error("that agent's prompt file is missing or outside .cohors/."));
      return void vscode.window.showTextDocument(vscode.Uri.file(file), { preview: true });
    }

    /* agents */
    case "prompt": {
      // One of the five launchpad prompts. Everything but plan-day works in a repo.
      if (!Agent.PROMPT_KINDS.includes(m.kind)) return;
      if (m.kind === "plan-day") return launch("plan-day", { runner: m.runner });
      const repo = repoWithPath(m.id);
      return repo ? launch(m.kind, { repo: repo.path, runner: m.runner }) : undefined;
    }
    case "setupHere": {
      const here = workspaceFolders()[0];
      if (!here) return void fail(new Error("open a folder first."));
      return launch(Agent.PROMPT_KINDS.includes(m.kind) ? m.kind : "setup-repo", { repo: here, runner: m.runner });
    }
    case "agent":
      return runAgent(m.id, m.agent, m.runner);
    case "task": {
      const repo = repoWithPath(m.id);
      return repo ? runTask(repo, m.task, m.runner) : undefined;
    }
    case "focus": {
      // A focus-board item names its repository by name and its task by `ref`.
      const item = ((lastData && lastData.launchpad && lastData.launchpad.board.focus) || []).find((f) => f.id === m.item);
      const repo = item && lastData.overview.repos.find((r) => r.name === item.repo && r.path && path.isAbsolute(r.path));
      if (!item || !repo) return void fail(new Error("that focus item does not point at a repository cohors knows."));
      return runTask(repo, item.ref || item.id, m.runner);
    }
    case "resume": {
      const repo = repoWithPath(m.id);
      return repo ? launch("resume", { repo: repo.path, session: m.session, runner: m.runner }) : undefined;
    }
    case "start":
      return startIn(m.id, m.runner);
    case "suggestion":
      return actOnSuggestion(m);

    /* standup */
    case "standup": {
      const today = m.window === "today";
      try { post({ type: "standup", window: today ? "today" : "week", data: await cli.standup(today) }); }
      catch (e) { post({ type: "standup", window: today ? "today" : "week", error: e.message }); }
      return;
    }
    case "copyStandup": {
      const md = await cli.standupMarkdown(m.window === "today");
      await vscode.env.clipboard.writeText(md);
      return void post({ type: "toast", text: "Standup copied as markdown" });
    }

    /* devices */
    case "devices":
      return void post({ type: "devices", data: await Devices.state(!!m.force) });
    case "android": {
      if (m.action === "stop") { await Devices.stopAndroid(); }
      else {
        const r = await Devices.bootAndroid();
        (r.ok ? vscode.window.showInformationMessage : vscode.window.showErrorMessage)(`cohors: ${r.message}`);
      }
      return void setTimeout(async () => post({ type: "devices", data: await Devices.state(true) }), m.action === "stop" ? 2500 : 15000);
    }
    case "ios":
      await Devices.ios(m.action, m.udid);
      return void post({ type: "devices", data: await Devices.state(true) });
    case "port": {
      const port = Number(m.port);
      if (!Number.isInteger(port) || port < 1 || port > 65535) return;
      const url = `http://localhost:${port}`;
      return m.external
        ? vscode.env.openExternal(vscode.Uri.parse(url))
        : vscode.commands.executeCommand("simpleBrowser.show", url);
    }

    /* settings and help */
    case "copy":
      await vscode.env.clipboard.writeText(String(m.text || ""));
      return void post({ type: "toast", text: "Copied" });
    case "settings":
      return vscode.commands.executeCommand("cohors.openSettings");
    case "useWorkspaceRoots":
      return vscode.commands.executeCommand("cohors.useWorkspaceRoots");
    case "installHelp":
      return vscode.commands.executeCommand("cohors.installHelp");
    case "openFolder":
      return vscode.commands.executeCommand("workbench.action.files.openFolder");
    default:
      return;
  }
}

/* ───────── sidebar: six panes in the activity-bar container ───────── */

// The container holds one view per section of the overview, and VS Code draws
// them as it draws Explorer's panes: each has a header that opens, closes,
// reorders and hides it. media/side.js draws the inside of a pane and
// `sidePart` in media/view.js says what is in it. Every pane shows the same
// data the dashboard tab does, and its rows open that tab at the right place.
const PANES = {
  "cohors.fleet": "fleet",
  "cohors.next": "next",
  "cohors.suggested": "suggested",
  "cohors.risk": "risk",
  "cohors.tasks": "tasks",
  "cohors.commits": "commits",
  "cohors.repos": "repos",
};

function paneProvider(part) {
  return {
    resolveWebviewView(view) {
      sides.set(part, view);
      output.info(`sidebar: ${part} pane opened`);
      view.webview.options = {
        enableScripts: true,
        localResourceRoots: [vscode.Uri.file(path.join(EXT_DIR, "media"))],
      };
      view.webview.html = html(view.webview, "side.js", "side", part);
      view.onDidDispose(() => { sides.delete(part); viewsChanged(); });
      view.onDidChangeVisibility(() => {
        viewsChanged();
        if (!streamLive && view.visible && Date.now() - lastRefresh > 30000) refresh();
      });
      view.webview.onDidReceiveMessage((m) => onSideMessage(m, part).catch(fail));
      labelPanes();
      armTimer();
      viewsChanged();
    },
  };
}

// The count on each pane's header, and the number of repositories with work
// at risk as a badge on the activity-bar icon, so it shows with the sidebar
// closed.
function labelPanes() {
  const counts = lastData && lastData.status === "ok" ? {
    next: lastData.overview.actions.length,
    suggested: (lastData.suggestions || []).length,
    risk: lastData.overview.repos.filter((r) => r.at_risk).length,
    tasks: (lastData.overview.figures && lastData.overview.figures.open_tasks) || 0,
    commits: (lastData.overview.figures && lastData.overview.figures.commits_week) || 0,
    repos: lastData.overview.repos.length,
  } : null;
  for (const [part, view] of sides) {
    if (part === "fleet") continue;
    view.description = counts ? String(counts[part]) : "";
    if (part === "risk") {
      view.badge = counts && counts.risk
        ? { value: counts.risk, tooltip: `${counts.risk} ${counts.risk === 1 ? "repository has" : "repositories have"} work at risk` }
        : undefined;
    }
  }
}

// A pane asks for very little: its data, the dashboard at some place, and
// the handful of housekeeping actions the dashboard also offers. Anything
// else it might send is ignored.
async function onSideMessage(m, part) {
  if (!m || typeof m.type !== "string") return;
  switch (m.type) {
    case "ready": {
      // The pane's script ran and asked for its data.
      output.info(`sidebar: ${part} pane ready`);
      const view = sides.get(part);
      if (lastData && view) view.webview.postMessage({ type: "data", state: lastData });
      return refresh(!lastData);
    }
    case "show":
      return show({ page: m.page || "overview", repo: m.repo || undefined });
    // The housekeeping the dashboard offers too, handled the same way.
    case "refresh": case "redetect": case "settings": case "installHelp":
    case "useWorkspaceRoots": case "openFolder": case "copy": case "suggestion":
      return onMessage(m);
  }
}

/* ───────── lifecycle ───────── */

// CSS hot-swaps in place, a webview script reloads the webview (its state
// survives via getState), host code restarts the extension host. Development
// only: this is the one place a wholesale reload is acceptable.
function devReload(context) {
  const w = vscode.workspace.createFileSystemWatcher(
    new vscode.RelativePattern(vscode.Uri.file(EXT_DIR), "{media,src}/*.{css,js}"));
  let t = null;
  const pending = new Set();
  const flush = () => {
    const files = [...pending]; pending.clear();
    if (files.some((f) => f.includes(`${path.sep}src${path.sep}`))) {
      // Every window runs this watcher; only the one you are looking at restarts.
      if (!vscode.window.state.focused) return;
      return vscode.commands.executeCommand("workbench.action.restartExtensionHost");
    }
    if (!panel) return;
    if (files.some((f) => f.endsWith(".js"))) { panel.webview.html = html(panel.webview); return; }
    files.forEach((f) => post({ type: "dev-css", file: path.basename(f) }));
  };
  w.onDidChange((u) => { pending.add(u.fsPath); clearTimeout(t); t = setTimeout(flush, 150); });
  context.subscriptions.push(w);
}

function activate(context) {
  ctx = context;
  if (context.extensionMode === vscode.ExtensionMode.Development) devReload(context);


  context.subscriptions.push(
    ...Object.entries(PANES).map(([id, part]) =>
      vscode.window.registerWebviewViewProvider(id, paneProvider(part), {
        webviewOptions: { retainContextWhenHidden: true },
      })),
    vscode.workspace.registerTextDocumentContentProvider(PROMPT_SCHEME, promptProvider),
    vscode.commands.registerCommand("cohors.show", show),
    // vscode://rushirb2001.cohors/show opens the dashboard, so a terminal, a
    // README or an installer can link straight to it. Any page can open such a
    // link, so it only ever shows a view. It never runs a command, and it
    // ignores every other path and all parameters.
    vscode.window.registerUriHandler({
      handleUri(uri) {
        if (uri.path === "/show") show();
        // .../side brings the sidebar forward. Also only a view.
        if (uri.path === "/side") vscode.commands.executeCommand("cohors.fleet.focus");
      },
    }),
    vscode.commands.registerCommand("cohors.refresh", () => refresh(true)),
    vscode.commands.registerCommand("cohors.fetchAll", () => runVerb("fetch", { all: true })),
    vscode.commands.registerCommand("cohors.setupRepo", async () => {
      const here = workspaceFolders()[0];
      if (!here) return void fail(new Error("open a folder first."));
      const runner = await pickRunner();
      if (runner) await launch("setup-repo", { repo: here, runner });
    }),
    vscode.commands.registerCommand("cohors.planDay", async () => {
      const runner = await pickRunner();
      if (runner) await launch("plan-day", { runner });
    }),
    vscode.commands.registerCommand("cohors.handBack", handBackCommand),
    vscode.commands.registerCommand("cohors.useWorkspaceRoots", async () => {
      const folders = workspaceFolders();
      if (!folders.length) return void fail(new Error("open a folder first."));
      await cfg().update("roots", folders, vscode.ConfigurationTarget.Workspace);
      vscode.window.showInformationMessage(
        `cohors now scans ${folders.length === 1 ? "this workspace's folder" : `this workspace's ${folders.length} folders`}. Clear cohors.roots in the workspace settings to go back to your cohors config.`);
    }),
    vscode.commands.registerCommand("cohors.showContract", async () => {
      try {
        const doc = await vscode.workspace.openTextDocument({ language: "json", content: await cli.contract() });
        await vscode.window.showTextDocument(doc, { preview: true });
      } catch (e) { fail(e); }
    }),
    vscode.commands.registerCommand("cohors.openSettings", () =>
      vscode.commands.executeCommand("workbench.action.openSettings", `@ext:${context.extension.id}`)),
    vscode.commands.registerCommand("cohors.installHelp", () =>
      vscode.env.openExternal(vscode.Uri.parse(INSTALL_URL))),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (!e.affectsConfiguration("cohors")) return;
      cli.reset(); agentInfo = null; versionCache = null;
      // Another binary, other roots: a new stream.
      stopStream(); noWatch.clear(); lastSuggestions = null; lastUpdate = null; lineState = null; lineAt = 0;
      armTimer();
      refresh(true);
      startStream();
    }),
    vscode.workspace.onDidGrantWorkspaceTrust(() => refresh(true)),
  );

  // What the user asked to have open when a window starts.
  const onStart = cfg().get("openOnStartup", "off");
  if (onStart === "sidebar" || onStart === "both") vscode.commands.executeCommand("cohors.fleet.focus");
  if (onStart === "dashboard" || onStart === "both") show();

  // Watchers, so the dashboard reflects reality without waiting for a poll.
  // A bare "**/…" glob only covers the OPEN workspace folders; anything
  // outside them needs an absolute RelativePattern base.
  const watch = (pattern, label) => {
    try {
      const w = vscode.workspace.createFileSystemWatcher(pattern);
      const go = () => { if (panel) nudge(); };
      w.onDidCreate(go); w.onDidChange(go); w.onDidDelete(go);
      context.subscriptions.push(w);
    } catch (e) { console.error(`cohors: could not watch ${label}`, e); }
  };
  // A repository's launchpad file, in any open workspace folder.
  watch("**/.cohors/*.json", "workspace launchpad files");
  // The cross-repo focus board, which lives in the home directory (or where
  // COHORS_HOME says, the same override cohors itself honours).
  const boardHome = process.env.COHORS_HOME || path.join(os.homedir(), ".cohors");
  watch(new vscode.RelativePattern(vscode.Uri.file(boardHome), "*.json"), "the focus board");
  // Branch switches and commits move HEAD; staging and committing move the index.
  for (const f of vscode.workspace.workspaceFolders || []) {
    watch(new vscode.RelativePattern(f, ".git/{HEAD,index}"), `${f.name} git state`);
  }

  // Did another window ask this one to start working here?
  const here = workspaceFolders()[0] || null;
  let pending = null;
  try { pending = Local.takePending(pendingDir(), here); } catch { /* nothing queued */ }
  if (pending && pending.kind === "start") launch("start", { repo: here, runner: pending.runner || undefined });

  const mode = cfg().get("openOnStartup", "emptyWindow");
  if (mode === "always" || (mode === "emptyWindow" && !workspaceFolders().length)) show();
}

function deactivate() { clearInterval(timer); clearTimeout(nudgeTimer); stopStream(); }

module.exports = { activate, deactivate };
