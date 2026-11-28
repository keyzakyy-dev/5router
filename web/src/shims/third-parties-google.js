// @next/third-parties/google shim. Next renders <GoogleAnalytics> as two next/script tags
// (afterInteractive): an inline gtag bootstrap and the googletagmanager loader. There is no
// next/script in the SPA, so the same two elements are appended once on mount, with Next's
// ids/attributes, placed before <next-route-announcer> like Next does. Before this, the head
// preload fired and nothing ever consumed it.
import { useEffect } from "react";

export function GoogleAnalytics({ gaId, debugMode, dataLayerName = "dataLayer", nonce }) {
  useEffect(() => {
    if (document.getElementById("_next-ga-init")) return;
    const init = document.createElement("script");
    init.id = "_next-ga-init";
    init.setAttribute("data-nscript", "afterInteractive");
    if (nonce) init.nonce = nonce;
    init.text = `
          window['${dataLayerName}'] = window['${dataLayerName}'] || [];
          function gtag(){window['${dataLayerName}'].push(arguments);}
          gtag('js', new Date());

          gtag('config', '${gaId}' ${debugMode ? ",{ 'debug_mode': true }" : ""});`;

    const loader = document.createElement("script");
    loader.id = "_next-ga";
    loader.src = `https://www.googletagmanager.com/gtag/js?id=${gaId}`;
    loader.setAttribute("data-nscript", "afterInteractive");
    if (nonce) loader.nonce = nonce;

    // Next emits both scripts before <next-route-announcer>; keep that order.
    const anchor = document.querySelector("next-route-announcer");
    document.body.insertBefore(init, anchor);
    document.body.insertBefore(loader, anchor);
  }, [gaId, debugMode, dataLayerName, nonce]);
  return null;
}
