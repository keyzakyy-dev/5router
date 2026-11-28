// Google Analytics tags: an inline gtag bootstrap and the googletagmanager loader,
// appended once on mount before <route-announcer>.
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
    const anchor = document.querySelector("next-route-announcer");  // custom element the announcer renders
    document.body.insertBefore(init, anchor);
    document.body.insertBefore(loader, anchor);
  }, [gaId, debugMode, dataLayerName, nonce]);
  return null;
}
