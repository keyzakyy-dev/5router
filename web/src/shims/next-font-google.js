// next/font/google shim. The real `Inter({ variable: "--font-inter" })` emits a generated
// CSS-module class `_09p2wq_variable` that sets `--font-inter: "Inter", "Inter Fallback"`.
// That exact class already ships in the prebuilt Next stylesheet we serve verbatim, so the
// shim only hands back the same class name — no second font pipeline.
export function Inter() {
  return { className: "_09p2wq_className", variable: "_09p2wq_variable", style: { fontFamily: "Inter, Inter Fallback" } };
}

export function Roboto_Mono() {
  return { className: "", variable: "", style: {} };
}
