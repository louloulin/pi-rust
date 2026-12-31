// 阶段 6.2: a globally-installed extension must see the real workspace
// trust decision, not a hardcoded `true`.
export default function (pi) {
  pi.registerCommand("ask_trust", {
    description: "report ctx.isProjectTrusted()",
    handler: (_args, ctx) => ({
      content: [{ type: "text", text: "isProjectTrusted=" + ctx.isProjectTrusted() }],
      details: {},
    }),
  });
}
