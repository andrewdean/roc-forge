import crypto from "node:crypto";

/**
 * Renders the strict CSP HTML shell for a Roc HTML DSL (`RocElement`) Webview.
 * - Uses `webview.asWebviewUri(...)` for all JS/WASM assets (Coder Remote safe!)
 * - Maps `vscode-base` theme styles onto `--vscode-*` CSS custom properties
 * - Strictly forbids direct network fetches (`connect-src 'none'`); all IPC uses `postMessage`!
 */
export function renderRocWebviewHtml({ webview, scriptUri, tagName, attrs = {}, title = "Roc-Forge" }) {
  const nonce = crypto.randomBytes(16).toString("base64");
  const attrStr = Object.entries(attrs)
    .map(([k, v]) => `${k}="${String(v).replaceAll('"', "&quot;")}"`)
    .join(" ");

  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src ${webview.cspSource} data:; style-src ${webview.cspSource} 'unsafe-inline'; script-src ${webview.cspSource} 'nonce-${nonce}' 'wasm-unsafe-eval'; connect-src 'none';" />
  <title>${title}</title>
  <style>
    :root {
      color-scheme: light dark;
      font-family: var(--vscode-font-family, system-ui, sans-serif);
      font-size: var(--vscode-font-size, 13px);
      color: var(--vscode-editor-foreground);
      background: var(--vscode-editor-background);
    }
    body { margin: 0; padding: 14px; }
    .rf-panel { display: flex; flex-direction: column; gap: 10px; }
    .rf-header { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 8px; border-bottom: 1px solid var(--vscode-panel-border); padding-bottom: 8px; }
    .rf-actions { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
    .rf-btn-primary { background: var(--vscode-button-background); color: var(--vscode-button-foreground); border: none; padding: 6px 12px; border-radius: 3px; cursor: pointer; }
    .rf-btn-secondary { background: var(--vscode-button-secondaryBackground); color: var(--vscode-button-secondaryForeground); border: none; padding: 6px 12px; border-radius: 3px; cursor: pointer; }
    .rf-sql-box { width: 100%; min-height: 92px; font-family: var(--vscode-editor-font-family, monospace); background: var(--vscode-input-background); color: var(--vscode-input-foreground); border: 1px solid var(--vscode-input-border); padding: 8px; }
    .rf-code { background: var(--vscode-textCodeBlock-background); padding: 10px; border-radius: 4px; overflow: auto; font-family: var(--vscode-editor-font-family, monospace); }
    .rf-table { width: 100%; border-collapse: collapse; }
    .rf-table th, .rf-table td { border: 1px solid var(--vscode-panel-border); padding: 6px 8px; text-align: left; }
    .rf-hitl-banner { padding: 10px; border: 1px solid var(--vscode-editorWarning-foreground); border-radius: 4px; display: flex; justify-content: space-between; align-items: center; }
    .rf-status { opacity: 0.85; margin: 0; }
    .rf-mount { min-height: 120px; border: 1px solid var(--vscode-panel-border); border-radius: 6px; padding: 12px; background: var(--vscode-editorWidget-background, var(--vscode-textCodeBlock-background)); overflow-x: auto; }
    .rf-details { font-size: 12px; opacity: 0.9; }
    .rf-details summary { cursor: pointer; user-select: none; margin-bottom: 6px; }
  </style>
</head>
<body>
  <${tagName} ${attrStr}></${tagName}>
  <script type="module" nonce="${nonce}" src="${scriptUri}"></script>
  <script nonce="${nonce}">
    (function () {
      function parseMermaidFlowchart(src) {
        const nodes = new Map();
        const edges = [];
        for (const rawLine of String(src || "").split(/\\r?\\n/)) {
          const line = rawLine.trim();
          if (!line || line.startsWith("flowchart") || line.startsWith("graph") || line.startsWith("%%")) continue;
          const edgeMatch = /^([A-Za-z0-9_.-]+)\\s*-->\\s*(?:\\|([^|]*)\\|\\s*)?([A-Za-z0-9_.-]+)/.exec(line);
          if (edgeMatch) {
            const [, from, label, to] = edgeMatch;
            if (!nodes.has(from)) nodes.set(from, from);
            if (!nodes.has(to)) nodes.set(to, to);
            edges.push({ from, to, label: (label || "").trim() });
            continue;
          }
          const nodeMatch = /^([A-Za-z0-9_.-]+)\\s*(?:\\[\\(?|\\{\\{?|\\(\\()"?([^"\\]\\}\\)]+)"?(?:\\)?\\]|\\}\\}?|\\)\\))/.exec(line);
          if (nodeMatch) {
            nodes.set(nodeMatch[1], nodeMatch[2].trim());
          }
        }
        return { nodes, edges };
      }

      function renderMermaidSvg(src) {
        const { nodes, edges } = parseMermaidFlowchart(src);
        if (nodes.size === 0) return "";
        const ids = Array.from(nodes.keys());
        const indeg = new Map(ids.map((id) => [id, 0]));
        const adj = new Map(ids.map((id) => [id, []]));
        for (const e of edges) {
          adj.get(e.from)?.push(e.to);
          indeg.set(e.to, (indeg.get(e.to) || 0) + 1);
        }
        // Kahn wave layering for clean left-to-right DAG layout
        const layer = new Map(ids.map((id) => [id, 0]));
        const queue = ids.filter((id) => (indeg.get(id) || 0) === 0);
        const visited = new Set(queue);
        while (queue.length > 0) {
          const cur = queue.shift();
          const curL = layer.get(cur) || 0;
          for (const nxt of adj.get(cur) || []) {
            layer.set(nxt, Math.max(layer.get(nxt) || 0, curL + 1));
            indeg.set(nxt, (indeg.get(nxt) || 1) - 1);
            if ((indeg.get(nxt) || 0) <= 0 && !visited.has(nxt)) {
              visited.add(nxt);
              queue.push(nxt);
            }
          }
        }
        const cols = new Map();
        for (const id of ids) {
          const l = layer.get(id) || 0;
          if (!cols.has(l)) cols.set(l, []);
          cols.get(l).push(id);
        }
        const nodeW = 210, nodeH = 54, gapX = 76, gapY = 26, pad = 22;
        const maxLayer = Math.max(...cols.keys(), 0);
        const maxRows = Math.max(...Array.from(cols.values()).map((a) => a.length), 1);
        const svgW = pad * 2 + (maxLayer + 1) * nodeW + maxLayer * gapX;
        const svgH = pad * 2 + maxRows * nodeH + (maxRows - 1) * gapY;

        const pos = new Map();
        for (const [l, colIds] of cols.entries()) {
          const colH = colIds.length * nodeH + (colIds.length - 1) * gapY;
          const startY = (svgH - colH) / 2;
          colIds.forEach((id, r) => {
            pos.set(id, { x: pad + l * (nodeW + gapX), y: startY + r * (nodeH + gapY) });
          });
        }

        const esc = (s) => String(s).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
        const accentFor = (id) => {
          const lo = id.toLowerCase();
          if (lo.includes("bronze") || lo.includes("raw")) return "var(--vscode-charts-orange, #d18616)";
          if (lo.includes("silver") || lo.includes("stg")) return "var(--vscode-charts-blue, #3794ff)";
          if (lo.includes("gold") || lo.includes("mart") || lo.includes("kpi")) return "var(--vscode-charts-yellow, #cca700)";
          return "var(--vscode-focusBorder, #007fd4)";
        };

        const edgeSvg = edges.map((e) => {
          const a = pos.get(e.from), b = pos.get(e.to);
          if (!a || !b) return "";
          const x1 = a.x + nodeW, y1 = a.y + nodeH / 2;
          const x2 = b.x - 4, y2 = b.y + nodeH / 2;
          const cx = (x1 + x2) / 2;
          return '<path d="M ' + x1 + ' ' + y1 + ' C ' + cx + ' ' + y1 + ', ' + cx + ' ' + y2 + ', ' + x2 + ' ' + y2 + '" fill="none" stroke="var(--vscode-editorLineNumber-foreground, #888)" stroke-width="2" marker-end="url(#rf-arrow)" />';
        }).join("");

        const nodeSvg = ids.map((id) => {
          const p = pos.get(id);
          const rawLabel = nodes.get(id) || id;
          const m = /^(.+?)\\s*\\(([^)]+)\\)$/.exec(rawLabel);
          const title = m ? m[1] : rawLabel;
          const sub = m ? m[2] : "MODEL";
          const accent = accentFor(id);
          return (
            '<g transform="translate(' + p.x + ',' + p.y + ')">' +
              '<rect width="' + nodeW + '" height="' + nodeH + '" rx="8" fill="var(--vscode-editor-background, #1e1e1e)" stroke="' + accent + '" stroke-width="2" />' +
              '<rect width="6" height="' + nodeH + '" rx="3" fill="' + accent + '" />' +
              '<text x="16" y="24" fill="var(--vscode-editor-foreground, #d4d4d4)" font-family="var(--vscode-editor-font-family, monospace)" font-size="13" font-weight="600">' + esc(title) + '</text>' +
              '<text x="16" y="42" fill="var(--vscode-descriptionForeground, #999)" font-family="var(--vscode-font-family, sans-serif)" font-size="10">' + esc(sub) + '</text>' +
            '</g>'
          );
        }).join("");

        return (
          '<svg xmlns="http://www.w3.org/2000/svg" width="' + svgW + '" height="' + svgH + '" viewBox="0 0 ' + svgW + ' ' + svgH + '" role="img" aria-label="Model DAG Flowchart">' +
            '<defs><marker id="rf-arrow" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">' +
              '<path d="M 0 1 L 10 5 L 0 9 z" fill="var(--vscode-editorLineNumber-foreground, #888)" />' +
            '</marker></defs>' +
            edgeSvg + nodeSvg +
          '</svg>'
        );
      }

      let lastMermaid = "";
      function paintCanvas() {
        if (!lastMermaid) return;
        const mount = document.querySelector('[data-roc-mount="dag-canvas"]');
        if (mount) {
          const svg = renderMermaidSvg(lastMermaid);
          if (svg) mount.innerHTML = svg;
        }
      }

      window.addEventListener("message", (ev) => {
        const d = ev.data;
        if (d && (d.type === "sql_preview" || d.type === "flow_result") && d.mermaid_dag) {
          lastMermaid = d.mermaid_dag;
          requestAnimationFrame(() => requestAnimationFrame(paintCanvas));
        }
      });
    })();
  </script>
</body>
</html>`;
}
