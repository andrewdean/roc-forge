import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { RocForgeLspClient } from "../src/lsp_client.mjs";
import { renderRocWebviewHtml } from "../src/webview_shell.mjs";
import { ExtensionLogic } from "../dist/gen/ExtensionLogic.js";
import { UdfWorkbench } from "../dist/gen/UdfWorkbench.js";
import { SqlExplorer } from "../dist/gen/SqlExplorer.js";
import { FlowRunner } from "../dist/gen/FlowRunner.js";

const rootDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = path.resolve(rootDir, "..", "..");

test("All three Roc HTML DSL Webviews run init -> update(VscodeMessage) -> view cleanly with zero undefined globals", () => {
  // 1. UdfWorkbench
  const [m0] = UdfWorkbench.init([{ name: "udf-name", value: "roc_fee" }]);
  const [m1] = UdfWorkbench.update(m0, {
    tag: "VscodeMessage",
    val: [
      "host",
      JSON.stringify({
        type: "udf_result",
        ok: true,
        results: [{ engine: "DirectWasm", ok: true, elapsed_us: 120, parity_match: true, rows_json: [{ fee: 1.0 }], error: "" }],
      }),
    ],
  });
  assert.equal(m1.runs.length, 1);
  assert.equal(m1.runs[0].engine, "DirectWasm");
  assert.equal(m1.runs[0].elapsed_us, "120");
  assert.ok(UdfWorkbench.view(m1));

  // 2. SqlExplorer (including Mounted lifecycle event from Html.mount & multi-line SQL JSON escaping!)
  const [s0] = SqlExplorer.init([{ name: "dialect", value: "snowflake" }]);
  const [sMounted, sMountedCmds] = SqlExplorer.update(s0, { tag: "Mounted", val: ["dag-canvas", {}] });
  assert.deepEqual(sMountedCmds, []);
  const [s1] = SqlExplorer.update(sMounted, {
    tag: "VscodeMessage",
    val: ["host", JSON.stringify({ type: "sql_preview", compiled_sql: "SELECT \"a\"\nFROM t", mermaid_dag: "flowchart LR", column_lineage: "[]" })],
  });
  assert.equal(s1.compiled_sql, "SELECT \"a\"\nFROM t");
  const [, execCmds] = SqlExplorer.update(s1, { tag: "ExecuteClicked" });
  assert.equal(JSON.parse(execCmds[0].val).sql, "SELECT \"a\"\nFROM t");
  assert.ok(SqlExplorer.view(s1));

  // 3. FlowRunner (including flow_context auto-params, SetParamsJson & RunClicked payload)
  const [f0] = FlowRunner.init([{ name: "entrypoint", value: "main" }]);
  const [fCtx] = FlowRunner.update(f0, {
    tag: "VscodeMessage",
    val: [
      "host",
      JSON.stringify({
        type: "flow_context",
        entrypoint: "build_wap_flow",
        param_hint: "Signature: build_wap_flow(cfg)",
        params_json: '{"flow_name":"wap_demo"}',
      }),
    ],
  });
  assert.equal(fCtx.entrypoint, "build_wap_flow");
  assert.equal(fCtx.params_json, '{"flow_name":"wap_demo"}');
  const [fEdited] = FlowRunner.update(fCtx, { tag: "SetParamsJson", val: '{"flow_name":"custom"}' });
  const [, fRunCmds] = FlowRunner.update(fEdited, { tag: "RunClicked" });
  assert.equal(JSON.parse(fRunCmds[0].val).params_json, '{"flow_name":"custom"}');
  const [f1] = FlowRunner.update(fEdited, {
    tag: "VscodeMessage",
    val: ["host", JSON.stringify({ type: "flow_event", phase: "awaiting_hitl", gate_id: "steward_signoff" })],
  });
  assert.equal(f1.hitl_gate_id, "steward_signoff");
  assert.ok(FlowRunner.view(f1));
});

test("Roc-compiled ExtensionLogic enforces prod mutation guard and message routing", () => {
  const devSafety = ExtensionLogic.check_profile_mutation_safety("dev", true);
  assert.equal(devSafety.tag, "Allowed");

  const prodSafety = ExtensionLogic.check_profile_mutation_safety("prod", true);
  assert.equal(prodSafety.tag, "ConfirmProdMutation");
  assert.match(prodSafety.val, /production/i);

  assert.equal(ExtensionLogic.route_webview_action("run_udf"), "rocForge/runUdf");
  assert.equal(ExtensionLogic.route_webview_action("compile_sql"), "rocForge/compileSqlPreview");
  assert.equal(ExtensionLogic.route_webview_action("deploy_udf_draft"), "porticoStudio.deployUdfDraft");
  assert.match(ExtensionLogic.format_status_bar("staging", "snowflake", true), /staging \(snowflake\)/);
});

test("Roc HTML DSL Webview shell enforces Coder-Remote CSP (`connect-src 'none'` + `wasm-unsafe-eval`)", () => {
  const html = renderRocWebviewHtml({
    webview: { cspSource: "vscode-webview://test" },
    scriptUri: "vscode-webview://test/UdfWorkbench.js",
    tagName: "rf-udf-workbench",
    attrs: { "udf-name": "roc_fee" },
    title: "UDF Workbench",
  });
  assert.match(html, /connect-src 'none'/);
  assert.match(html, /'wasm-unsafe-eval'/);
  assert.match(html, /<rf-udf-workbench udf-name="roc_fee"><\/rf-udf-workbench>/);
});

test("End-to-end stdio JSON-RPC round-trip against native `roc-forge lsp` (DataFusion UDF + SQL unit test)", async () => {
  const debugBin = path.join(repoRoot, "target", "debug", "roc-forge");
  const releaseBin = path.join(repoRoot, "target", "release", "roc-forge");
  const bin = fs.existsSync(debugBin) ? debugBin : releaseBin;
  assert.ok(fs.existsSync(bin), `expected built roc-forge binary at ${bin}`);

  const client = new RocForgeLspClient(bin, ["lsp", "--stdio"], repoRoot);
  const notifications = [];
  client.on("notification", (n) => notifications.push(n));
  client.start();

  try {
    const init = await client.request("initialize", { capabilities: {} });
    assert.equal(init.serverInfo.name, "roc-forge-lsp");
    client.notify("initialized", {});

    const udfRes = await client.request("rocForge/runUdf", {
      sql_name: "roc_e2e_fee",
      roc_fn: "fee",
      source: "fee : F64 -> F64\nfee = |x| x * 0.01\n",
      engine: "CompareAll",
      params: ["Float64"],
      return_type: "Float64",
      sample_sql: "SELECT roc_e2e_fee(500.0) AS fee_usd",
    });
    assert.equal(udfRes.ok, true);
    assert.equal(udfRes.results.length, 2);
    assert.equal(udfRes.results[0].parity_match, true);
    assert.equal(udfRes.results[1].parity_match, true);

    const artifacts = await client.request("rocForge/inspectArtifacts", {
      uri: "file:///workspace/sample_pipeline.roc",
      source: [
        'bronze = Model.define("bronze_trades", { query: Sql.query("SELECT 1 AS id"), materialization: View })',
        'silver = Model.define("silver_trades", { query: Sql.query("SELECT id FROM {{ ref(\\"bronze_trades\\") }}"), materialization: Table })',
        'roc_fee = |x| x * 0.01',
        'run_flow = |ctx| ctx |> Flow.step("ingest") |> Flow.hitl_gate("steward")',
        't1 = Model.unit_test(bronze, { name: "check_positive" })',
      ].join("\n"),
    });
    assert.equal(artifacts.models.length, 2);
    assert.equal(artifacts.models[0].name, "bronze_trades");
    assert.equal(artifacts.udfs.length, 1);
    assert.equal(artifacts.udfs[0].name, "roc_fee");
    assert.equal(artifacts.flows.length, 1);
    assert.equal(artifacts.flows[0].has_hitl, true);
    assert.equal(artifacts.unit_tests.length, 1);
    assert.equal(artifacts.unit_tests[0].name, "check_positive");
    assert.ok(Array.isArray(artifacts.entrypoints) && artifacts.entrypoints.length >= 2);

    // Parameterized procedure / flow execution: named JSON object & positional JSON array
    const paramSrc = [
      "scale_notional = |amount, factor| amount * factor",
      "greet_cfg = |cfg| Str.concat(\"hello_\", cfg.desk)",
    ].join("\n");
    const namedRun = await client.request("rocForge/runFlow", {
      uri: "file:///workspace/param_flow.roc",
      source: paramSrc,
      entrypoint: "scale_notional",
      env: "dev",
      principal: "alice",
      params_json: JSON.stringify({ amount: 250.0, factor: 2.5 }),
    });
    assert.equal(namedRun.ok, true);
    assert.equal(namedRun.result, 625.0);

    const posRun = await client.request("rocForge/runFlow", {
      uri: "file:///workspace/param_flow.roc",
      source: paramSrc,
      entrypoint: "scale_notional",
      env: "dev",
      principal: "alice",
      params_json: JSON.stringify([100.0, 3.0]),
    });
    assert.equal(posRun.ok, true);
    assert.equal(posRun.result, 300.0);

    const recRun = await client.request("rocForge/runFlow", {
      uri: "file:///workspace/param_flow.roc",
      source: paramSrc,
      entrypoint: "greet_cfg",
      env: "dev",
      principal: "alice",
      params_json: JSON.stringify({ desk: "rates" }),
    });
    assert.equal(recRun.ok, true);
    assert.equal(recRun.result, "hello_rates");

    // Structural record parameter detection + Hover + Go-to-Definition on `cfg`
    const cfgUri = "file:///workspace/wap_param_test.roc";
    const cfgSrc = [
      "build_wap_flow = |cfg| {",
      "    Flow.start(cfg.flow_name)",
      "    |> Flow.step(\"audit\", |_x| DqSql.compile_fused(\"stg\", cfg.checks, cfg.dialect))",
      "}",
    ].join("\n");
    client.notify("textDocument/didOpen", {
      textDocument: { uri: cfgUri, languageId: "roc", version: 1, text: cfgSrc },
    });
    const wapArtifacts = await client.request("rocForge/inspectArtifacts", { uri: cfgUri, source: cfgSrc });
    const wapEp = wapArtifacts.entrypoints.find((e) => e.name === "build_wap_flow");
    assert.deepEqual(wapEp.default_json, { checks: [], dialect: "", flow_name: "" });

    const hoverCfg = await client.request("textDocument/hover", {
      textDocument: { uri: cfgUri },
      position: { line: 0, character: 19 },
    });
    assert.match(hoverCfg?.contents?.value || "", /flow_name : Str/);
    assert.match(hoverCfg?.contents?.value || "", /checks : List\(_\)/);

    const defCfg = await client.request("textDocument/definition", {
      textDocument: { uri: cfgUri },
      position: { line: 1, character: 16 },
    });
    assert.equal(defCfg?.range?.start?.line, 0);
    assert.equal(defCfg?.range?.start?.character, 18);
  } finally {
    await client.stop();
  }
});
