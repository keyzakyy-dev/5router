// Plain JS (ESM) with no framework plugin: the product is a React SPA under `web/`
// plus the Rust backend under `rust/`.
export default [
  { ignores: ["**/node_modules/**", "web/dist/**", "rust/target/**", "gitbook/**"] },
  {
    files: ["**/*.js", "**/*.mjs"],
    languageOptions: {
      ecmaVersion: "latest",
      sourceType: "module",
      parserOptions: { ecmaFeatures: { jsx: true } },
    },
    rules: {
      "no-unused-vars": ["warn", { argsIgnorePattern: "^_", varsIgnorePattern: "^_" }],
      "no-undef": "off",
    },
  },
];
