// Thin CommonJS VS Code Extension Host Bootstrap (~190 LOC).
// All domain logic & Webviews are authored in Roc 0.1.0 and compiled to JS in `dist/gen/`.
// Runs in the Workspace Extension Host (`extensionKind: ["workspace"]`) for Coder Remote safety.
"use strict";

const vscode = require("vscode");
const path = require("node:path");
const fs = require("node:fs");

let client = null;
let extLogic = null;

function resolveRocForgeBinary(context) {
  const cfg = vscode.workspace.getConfiguration("rocForge");
  const configured = cfg.get("binaryPath", "").trim();
  if (configured && fs.existsSync(configured)) return configured;

  const fromEnv = (process.env.ROC_FORGE_BIN || "").trim();
  if (fromEnv && fs.existsSync(fromEnv)) return fromEnv;

  const platformBin = path.join(
    context.extensionPath,
    "bin",
    `${process.platform}-${process.arch}`,
    process.platform === "win32" ? "roc-forge.exe" : "roc-forge"
  );
  if (fs.existsSync(platformBin)) return platformBin;

  return "roc-forge";
}

async function activate(context) {
  const [{ RocForgeLspClient }, { renderRocWebviewHtml }, logicMod] = await Promise.all([
    import("./lsp_client.mjs"),
    import("./webview_shell.mjs"),
    import("../dist/gen/ExtensionLogic.js"),
  ]);
  extLogic = logicMod.ExtensionLogic;

  const binary = resolveRocForgeBinary(context);
  const rootPath = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath || process.cwd();
  const diagCollection = vscode.languages.createDiagnosticCollection("roc-forge");
  context.subscriptions.push(diagCollection);

  const statusBar = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  statusBar.command = "rocForge.selectProfile";
  const updateStatus = (ready) => {
    const cfg = vscode.workspace.getConfiguration("rocForge");
    statusBar.text = extLogic.format_status_bar(
      cfg.get("activeProfile", "dev"),
      cfg.get("sqlDialect", "datafusion"),
      ready
    );
    statusBar.show();
  };
  updateStatus(false);
  context.subscriptions.push(statusBar);

  client = new RocForgeLspClient(binary, ["lsp", "--stdio"], rootPath);
  client.on("notification", (msg) => {
    if (msg.method === "textDocument/publishDiagnostics" && msg.params?.uri) {
      const uri = vscode.Uri.parse(msg.params.uri);
      const diags = (msg.params.diagnostics || []).map((d) => {
        const range = new vscode.Range(
          d.range.start.line,
          d.range.start.character,
          d.range.end.line,
          d.range.end.character
        );
        const sev =
          d.severity === 2
            ? vscode.DiagnosticSeverity.Warning
            : vscode.DiagnosticSeverity.Error;
        const vd = new vscode.Diagnostic(range, d.message, sev);
        vd.source = d.source || "roc-forge";
        vd.code = d.code;
        return vd;
      });
      diagCollection.set(uri, diags);
    }
  });

  client.start();
  try {
    await client.request("initialize", {
      processId: process.pid,
      rootUri: vscode.workspace.workspaceFolders?.[0]?.uri.toString() || null,
      capabilities: {},
    });
    client.notify("initialized", {});
    updateStatus(true);
  } catch (err) {
    vscode.window.showWarningMessage(
      `Roc-Forge native LSP could not start (${err.message}). Configure rocForge.binaryPath or install roc-forge in workspace.`
    );
  }

  // Document sync -> LSP
  const sendOpen = (doc) => {
    if (doc.languageId === "roc") {
      client.notify("textDocument/didOpen", {
        textDocument: { uri: doc.uri.toString(), languageId: "roc", version: doc.version, text: doc.getText() },
      });
    }
  };
  vscode.workspace.textDocuments.forEach(sendOpen);
  context.subscriptions.push(
    vscode.workspace.onDidOpenTextDocument(sendOpen),
    vscode.workspace.onDidChangeTextDocument((e) => {
      if (e.document.languageId === "roc") {
        client.notify("textDocument/didChange", {
          textDocument: { uri: e.document.uri.toString(), version: e.document.version },
          contentChanges: [{ text: e.document.getText() }],
        });
      }
    }),
    vscode.workspace.onDidCloseTextDocument((doc) => {
      if (doc.languageId === "roc") {
        client.notify("textDocument/didClose", { textDocument: { uri: doc.uri.toString() } });
      }
    })
  );

  // Language providers bridged directly to `roc-forge lsp`
  const selector = { language: "roc" };
  context.subscriptions.push(
    vscode.languages.registerHoverProvider(selector, {
      async provideHover(doc, pos) {
        const res = await client.request("textDocument/hover", {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character },
        });
        if (!res?.contents?.value) return null;
        return new vscode.Hover(new vscode.MarkdownString(res.contents.value));
      },
    }),
    vscode.languages.registerCompletionItemProvider(
      selector,
      {
        async provideCompletionItems(doc, pos) {
          const items = await client.request("textDocument/completion", {
            textDocument: { uri: doc.uri.toString() },
            position: { line: pos.line, character: pos.character },
          });
          return (items || []).map((it) => {
            const ci = new vscode.CompletionItem(it.label, it.kind);
            if (it.detail) ci.detail = it.detail;
            if (it.documentation?.value) ci.documentation = new vscode.MarkdownString(it.documentation.value);
            if (it.insertText) {
              ci.insertText =
                it.insertTextFormat === 2
                  ? new vscode.SnippetString(it.insertText)
                  : it.insertText;
            }
            return ci;
          });
        },
      },
      ".",
      '"',
      ":"
    ),
    vscode.languages.registerDefinitionProvider(selector, {
      async provideDefinition(doc, pos) {
        const loc = await client.request("textDocument/definition", {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character },
        });
        if (!loc?.uri) return null;
        return new vscode.Location(
          vscode.Uri.parse(loc.uri),
          new vscode.Range(loc.range.start.line, loc.range.start.character, loc.range.end.line, loc.range.end.character)
        );
      },
    }),
    vscode.languages.registerCodeLensProvider(selector, {
      async provideCodeLenses(doc) {
        const lenses = await client.request("textDocument/codeLens", {
          textDocument: { uri: doc.uri.toString() },
        });
        return (lenses || []).map(
          (l) =>
            new vscode.CodeLens(
              new vscode.Range(l.range.start.line, l.range.start.character, l.range.end.line, l.range.end.character),
              l.command
            )
        );
      },
    })
  );

  // VS Code Test Explorer backed by DataFusion 56 `rocForge/runTests`
  const testController = vscode.tests.createTestController("rocForgeTests", "Roc-Forge Tests");
  testController.createRunProfile("Run in DataFusion", vscode.TestRunProfileKind.Run, async (request, token) => {
    const run = testController.createTestRun(request);
    const active = vscode.window.activeTextEditor?.document;
    if (active && active.languageId === "roc" && !token.isCancellationRequested) {
      const report = await client.request("rocForge/runTests", { uri: active.uri.toString() });
      const summary = extLogic.format_test_summary(report.passed || 0, report.failed || 0, active.fileName);
      run.appendOutput(`${summary}\r\n`);
      vscode.window.showInformationMessage(summary);
    }
    run.end();
  });
  context.subscriptions.push(testController);

  // Track the last active `.roc` document so clicking buttons inside focused Webviews
  // still targets the exact `.roc` file the user is authoring!
  let lastRocDoc = vscode.window.activeTextEditor?.document?.languageId === "roc"
    ? vscode.window.activeTextEditor.document
    : null;
  context.subscriptions.push(
    vscode.window.onDidChangeActiveTextEditor((ed) => {
      if (ed?.document?.languageId === "roc") lastRocDoc = ed.document;
    })
  );

  // Helper to open any Roc HTML DSL (`RocElement`) Webview (strictly `postMessage`-only for Coder Remote!)
  function openRocWebview(viewId, title, scriptFile, tagName, attrs, initialDoc = null) {
    const pinnedDoc = initialDoc || (vscode.window.activeTextEditor?.document?.languageId === "roc" ? vscode.window.activeTextEditor.document : lastRocDoc);
    const panel = vscode.window.createWebviewPanel(viewId, title, vscode.ViewColumn.Beside, {
      enableScripts: true,
      retainContextWhenHidden: true,
      localResourceRoots: [vscode.Uri.file(path.join(context.extensionPath, "dist", "gen"))],
    });
    const scriptUri = panel.webview.asWebviewUri(
      vscode.Uri.file(path.join(context.extensionPath, "dist", "gen", scriptFile))
    );

    const resolveTargetDoc = () => {
      const active = vscode.window.activeTextEditor?.document;
      if (active?.languageId === "roc") return active;
      if (pinnedDoc && !pinnedDoc.isClosed) return pinnedDoc;
      if (lastRocDoc && !lastRocDoc.isClosed) return lastRocDoc;
      return vscode.workspace.textDocuments.find((d) => d.languageId === "roc") || null;
    };

    const runSqlCompileAndPost = async (dialect) => {
      const targetDoc = resolveTargetDoc();
      if (!targetDoc) return;
      const result = await client.request("rocForge/compileSqlPreview", {
        uri: targetDoc.uri.toString(),
        dialect: dialect || vscode.workspace.getConfiguration("rocForge").get("sqlDialect", "datafusion"),
      });
      const modelSql = (result.models_compiled || [])
        .map((m) => `-- Model: ${m.name} (${m.materialization})\n${m.compiled_sql}`)
        .join("\n\n");
      const adHocSql = (result.ad_hoc_queries || []).map((q) => q.compiled_sql).join("\n\n");
      const lineageStr = JSON.stringify(result.column_lineage || [], null, 2);
      panel.webview.postMessage({
        type: "sql_preview",
        compiled_sql: modelSql || adHocSql || "-- No embedded SQL models or queries found in active file --",
        mermaid_dag: result.mermaid_dag || "flowchart LR\n  empty[No Model DAG in active file]",
        column_lineage: lineageStr,
      });
      panel.webview.postMessage({
        type: "sql_rows",
        row_count: String((result.models_compiled || []).length),
        rows: lineageStr,
      });
    };

    const postFlowContext = async (requestedEntrypoint) => {
      const targetDoc = resolveTargetDoc();
      if (!targetDoc) {
        panel.webview.postMessage({
          type: "flow_context",
          entrypoint: requestedEntrypoint || "main",
          param_hint: "No active .roc file found — open a .roc file and click Detect Params.",
          params_json: "{}",
        });
        return;
      }
      const fileLabel = path.basename(targetDoc.uri.fsPath || targetDoc.uri.toString());
      let info = null;
      try {
        info = await client.request("rocForge/inspectArtifacts", {
          uri: targetDoc.uri.toString(),
          source: targetDoc.getText(),
        });
      } catch (err) {
        panel.webview.postMessage({
          type: "flow_context",
          entrypoint: requestedEntrypoint || "main",
          param_hint: `Parameter inspection failed for ${fileLabel}: ${err?.message || err}`,
          params_json: "{}",
        });
        return;
      }
      const eps = info?.entrypoints || [];
      const flowNames = (info?.flows || []).map((f) => f.name);
      let chosen = eps.find((e) => e.name === requestedEntrypoint);
      if (!chosen && (!requestedEntrypoint || requestedEntrypoint === "main")) {
        chosen =
          eps.find((e) => e.name === "main!" || e.name === "main") ||
          eps.find((e) => flowNames.includes(e.name)) ||
          eps[0];
      }
      const availableList = eps.map((e) => e.name).slice(0, 8).join(", ");
      if (chosen) {
        const paramParts = (chosen.params || []).map((p, i) => {
          const ty = chosen.param_types?.[i];
          const compactTy = ty ? ty.replace(/\s+/g, " ") : "";
          return compactTy && compactTy !== "_" ? `${p}: ${compactTy}` : p;
        });
        const sigStr = `${chosen.name}(${paramParts.join(", ")})`;
        const tpl =
          chosen.default_json === null || chosen.default_json === undefined
            ? "{}"
            : JSON.stringify(chosen.default_json, null, 2);
        const flowInpTpl =
          chosen.is_flow_builder && chosen.default_flow_input
            ? JSON.stringify(chosen.default_flow_input, null, 2)
            : "";
        panel.webview.postMessage({
          type: "flow_context",
          entrypoint: chosen.name,
          param_hint: `${fileLabel} → ${sigStr}${chosen.is_flow_builder ? " [Flow builder]" : ""}${availableList ? ` · Entrypoints: ${availableList}` : ""}`,
          params_json: tpl,
          flow_input_json: flowInpTpl,
        });
      } else {
        panel.webview.postMessage({
          type: "flow_context",
          entrypoint: requestedEntrypoint || "main",
          param_hint: availableList
            ? `${fileLabel}: entrypoint '${requestedEntrypoint || "main"}' not found. Available: ${availableList}`
            : `${fileLabel}: no callable entrypoints found.`,
          params_json: "{}",
        });
      }
    };

    panel.webview.onDidReceiveMessage(async (msg) => {
      if (msg?.type === "ready" && msg?.view === "sql_explorer") {
        await runSqlCompileAndPost(attrs?.dialect);
        return;
      }
      if (msg?.type === "ready" && msg?.view === "flow_runner") {
        await postFlowContext(attrs?.entrypoint);
        return;
      }
      if (msg?.type === "detect_flow_params") {
        await postFlowContext(msg.entrypoint);
        return;
      }
      const rpc = extLogic.route_webview_action(msg?.type || "");
      if (!rpc) return;
      if (rpc.startsWith("porticoStudio.")) {
        await vscode.commands.executeCommand(rpc, msg);
        return;
      }
      if (msg.type === "compile_sql") {
        await runSqlCompileAndPost(msg.dialect);
        return;
      }
      if (rpc === "rocForge/runFlow") {
        const safety = extLogic.check_profile_mutation_safety(msg.env || "dev", true);
        if (safety.tag === "ConfirmProdMutation") {
          const choice = await vscode.window.showWarningMessage(safety.val, { modal: true }, "Run in Prod");
          if (choice !== "Run in Prod") return;
        }
      }
      const targetDoc = resolveTargetDoc();
      const payload = {
        ...msg,
        uri: msg.uri || targetDoc?.uri.toString() || "",
        source: msg.source || targetDoc?.getText() || "",
      };
      const result = await client.request(rpc, payload);
      if (msg.type === "execute_sql") {
        panel.webview.postMessage({
          type: "sql_rows",
          row_count: String(result.row_count || 0),
          rows: JSON.stringify(result.rows || result, null, 2),
        });
      } else {
        const replyType = msg.type === "run_udf" ? "udf_result" : "flow_result";
        panel.webview.postMessage({
          type: replyType,
          ...result,
          ...(replyType === "flow_result" ? { formatted_result: JSON.stringify(result, null, 2) } : {}),
        });
      }
    });
    panel.webview.html = renderRocWebviewHtml({ webview: panel.webview, scriptUri, tagName, attrs, title });
    return panel;
  }

  // Sidebar TreeView (`rocForge.workspaceExplorer`: "Models, UDFs & Flows")
  const treeEmitter = new vscode.EventEmitter();
  let cachedGroups = [];
  async function refreshWorkspaceTree() {
    const groups = {
      models: [],
      udfs: [],
      flows: [],
      tests: [],
    };
    try {
      const files = await vscode.workspace.findFiles("**/*.roc", "{**/target/**,**/node_modules/**}", 200);
      const seen = new Set();
      const targets = [];
      for (const fileUri of files) {
        const key = fileUri.toString();
        if (!seen.has(key)) {
          seen.add(key);
          targets.push({ uri: fileUri, text: null });
        }
      }
      for (const doc of vscode.workspace.textDocuments) {
        if (doc.languageId === "roc" && doc.uri.scheme === "file") {
          const key = doc.uri.toString();
          if (!seen.has(key)) {
            seen.add(key);
            targets.push({ uri: doc.uri, text: doc.getText() });
          }
        }
      }
      for (const entry of targets) {
        const fileUri = entry.uri;
        let text = entry.text;
        if (text === null) {
          try {
            text = fs.readFileSync(fileUri.fsPath, "utf8");
          } catch {
            continue;
          }
        }
        const info = await client
          .request("rocForge/inspectArtifacts", { uri: fileUri.toString(), source: text })
          .catch(() => null);
        if (!info) continue;
        const base = path.basename(fileUri.fsPath);
        for (const m of info.models || []) {
          groups.models.push({
            label: m.name,
            description: `${m.materialization} · ${base}:${m.line + 1}`,
            uri: fileUri,
            line: m.line,
            icon: "database",
            openCmd: "rocForge.previewSqlModel",
            openArg: { uri: fileUri.toString(), modelName: m.name },
          });
        }
        for (const u of info.udfs || []) {
          groups.udfs.push({
            label: u.name,
            description: `${u.kind} · ${base}:${u.line + 1}`,
            uri: fileUri,
            line: u.line,
            icon: "symbol-function",
            openCmd: "rocForge.openUdfWorkbench",
            openArg: { uri: fileUri.toString(), udfName: u.name, udfKind: u.kind },
          });
        }
        for (const f of info.flows || []) {
          groups.flows.push({
            label: f.name,
            description: `${f.steps} steps${f.has_hitl ? " (HITL)" : ""} · ${base}:${f.line + 1}`,
            uri: fileUri,
            line: f.line,
            icon: "git-merge",
            openCmd: "rocForge.openFlowRunner",
            openArg: { uri: fileUri.toString(), flowName: f.name },
          });
        }
        for (const t of info.unit_tests || []) {
          groups.tests.push({
            label: t.name,
            description: `DataFusion unit_test · ${base}:${t.line + 1}`,
            uri: fileUri,
            line: t.line,
            icon: "beaker",
            openCmd: "rocForge.runSqlUnitTest",
            openArg: { uri: fileUri.toString(), testName: t.name },
          });
        }
      }
    } catch {
      /* ignore scan error */
    }
    cachedGroups = [
      { id: "models", label: `SQL Models (${groups.models.length})`, icon: "database", children: groups.models },
      { id: "udfs", label: `UDFs (${groups.udfs.length})`, icon: "symbol-function", children: groups.udfs },
      { id: "flows", label: `Flows & Procedures (${groups.flows.length})`, icon: "git-merge", children: groups.flows },
      { id: "tests", label: `SQL Unit Tests (${groups.tests.length})`, icon: "beaker", children: groups.tests },
    ];
    treeEmitter.fire();
  }

  const workspaceTreeProvider = {
    onDidChangeTreeData: treeEmitter.event,
    getTreeItem(node) {
      if (node.children) {
        const item = new vscode.TreeItem(
          node.label,
          node.children.length > 0
            ? vscode.TreeItemCollapsibleState.Expanded
            : vscode.TreeItemCollapsibleState.Collapsed
        );
        item.iconPath = new vscode.ThemeIcon(node.icon);
        return item;
      }
      const item = new vscode.TreeItem(node.label, vscode.TreeItemCollapsibleState.None);
      item.description = node.description;
      item.iconPath = new vscode.ThemeIcon(node.icon);
      item.command = {
        command: "rocForge.jumpAndOpen",
        title: "Open Artifact",
        arguments: [node],
      };
      return item;
    },
    getChildren(node) {
      if (!node) return cachedGroups;
      return node.children || [];
    },
  };
  context.subscriptions.push(
    vscode.window.registerTreeDataProvider("rocForge.workspaceExplorer", workspaceTreeProvider),
    vscode.commands.registerCommand("rocForge.jumpAndOpen", async (node) => {
      if (!node?.uri) return;
      const doc = await vscode.workspace.openTextDocument(node.uri);
      const ed = await vscode.window.showTextDocument(doc, vscode.ViewColumn.One);
      lastRocDoc = doc;
      const pos = new vscode.Position(node.line || 0, 0);
      ed.selection = new vscode.Selection(pos, pos);
      ed.revealRange(new vscode.Range(pos, pos), vscode.TextEditorRevealType.InCenter);
    }),
    vscode.commands.registerCommand("rocForge.refreshExplorer", async () => {
      await refreshWorkspaceTree();
    }),
    vscode.workspace.onDidSaveTextDocument((doc) => {
      if (doc.languageId === "roc") void refreshWorkspaceTree();
    }),
    vscode.workspace.onDidOpenTextDocument((doc) => {
      if (doc.languageId === "roc") void refreshWorkspaceTree();
    })
  );
  void refreshWorkspaceTree();

  context.subscriptions.push(
    vscode.commands.registerCommand("rocForge.runExpect", async (arg) => {
      const uri = arg?.uri || vscode.window.activeTextEditor?.document.uri.toString();
      if (!uri) return;
      const report = await client.request("rocForge/runTests", { uri });
      vscode.window.showInformationMessage(extLogic.format_test_summary(report.passed, report.failed, uri));
    }),
    vscode.commands.registerCommand("rocForge.runSqlUnitTest", async (arg) => {
      const uri = arg?.uri || vscode.window.activeTextEditor?.document.uri.toString();
      if (!uri) return;
      const report = await client.request("rocForge/runTests", { uri });
      vscode.window.showInformationMessage(extLogic.format_test_summary(report.passed, report.failed, uri));
    }),
    vscode.commands.registerCommand("rocForge.openUdfWorkbench", (arg) => {
      openRocWebview("rocForge.udfWorkbench", "Roc UDF Workbench", "UdfWorkbench.js", "rf-udf-workbench", {
        "udf-name": arg?.udfName || "roc_fee",
        "udf-kind": arg?.udfKind || "Scalar",
      });
    }),
    vscode.commands.registerCommand("rocForge.previewSqlModel", () => {
      const dialect = vscode.workspace.getConfiguration("rocForge").get("sqlDialect", "datafusion");
      openRocWebview("rocForge.sqlExplorer", "Roc SQL & Lineage Explorer", "SqlExplorer.js", "rf-sql-explorer", {
        dialect,
      });
    }),
    vscode.commands.registerCommand("rocForge.openFlowRunner", (arg) => {
      const env = vscode.workspace.getConfiguration("rocForge").get("activeProfile", "dev");
      openRocWebview("rocForge.flowRunner", "Roc Flow & Procedure Runner", "FlowRunner.js", "rf-flow-runner", {
        entrypoint: arg?.flowName || "main",
        env,
      });
    }),
    vscode.commands.registerCommand("rocForge.selectProfile", async () => {
      const picked = await vscode.window.showQuickPick(["dev", "staging", "prod"], {
        placeHolder: "Select active profiles.toml environment",
      });
      if (picked) {
        await vscode.workspace.getConfiguration("rocForge").update("activeProfile", picked, true);
        updateStatus(true);
      }
    }),
    vscode.commands.registerCommand("rocForge.restartLsp", async () => {
      await client.stop();
      client.start();
      updateStatus(true);
    })
  );

  // Public Extension API consumed by `portico-studio-vscode`
  return {
    sendLspRequest: (method, params) => client.request(method, params),
    registerCatalogSchemas: (schemas) => client.request("rocForge/registerCatalogSchema", { schemas }),
    getActiveProfile: () => vscode.workspace.getConfiguration("rocForge").get("activeProfile", "dev"),
  };
}

async function deactivate() {
  if (client) await client.stop();
}

module.exports = { activate, deactivate };
