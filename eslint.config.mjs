// ESLint for the web UI (web/js, plain ES modules). Run from the repository root:
//   tests/ui/node_modules/.bin/eslint web/js
// No plugins or shared configs: the rules are listed here, the browser globals below.
const browser = Object.fromEntries([
  "window", "document", "location", "history", "localStorage", "sessionStorage", "fetch", "EventSource", "Node", "CSS",
  "setTimeout", "clearTimeout", "setInterval", "clearInterval", "URLSearchParams", "console",
].map((g) => [g, "readonly"]));

export default [
  {
    files: ["web/js/**/*.js"],
    languageOptions: { ecmaVersion: 2024, sourceType: "module", globals: browser },
    rules: {
      "no-undef": "error",
      "no-unused-vars": ["error", { args: "none", caughtErrors: "none" }],
      "no-unreachable": "error",
      "no-dupe-keys": "error",
      "no-duplicate-imports": "error",
      "no-self-assign": "error",
      "no-constant-condition": ["error", { checkLoops: false }],
      "no-shadow-restricted-names": "error",
      "no-redeclare": "error",
      "no-var": "error",
      "prefer-const": "error",
      eqeqeq: ["error", "always"],
      // all text goes through textContent: no HTML strings with data
      "no-restricted-properties": ["error",
        { property: "innerHTML", message: "use el()/textContent" },
        { property: "outerHTML", message: "use el()/textContent" }],
      "no-restricted-syntax": ["error", { selector: "CallExpression[callee.property.name='insertAdjacentHTML']", message: "use el()" }],
    },
  },
];
