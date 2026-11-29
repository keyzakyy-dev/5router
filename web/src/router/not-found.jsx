// Next's built-in 404 page (app router default when no not-found.js exists) + its default
// exception CSS. Markup and inline styles are copied from the reference output so the DOM
// snapshot matches. The extra <title>/noindex for a 404 live in index.html's head patch.
import { useEffect } from "react";

// `title` says where the 404 `<title>` goes: a streamed 404 document keeps the app title
// first (`page.title()` reads that one), while Next's client-side `notFound()` swap puts
// the 404 title in front of it. `false` adds no title at all.
export default function NotFound({ title: placement = "last" }) {
  // The reference 404 document drops the font preload and adds its own robots/title
  // entries. Mirror that here and undo it when another route mounts.
  useEffect(() => {
    const preload = document.head.querySelector('link[rel="preload"][as="font"]');
    const robots = document.createElement("meta");
    robots.name = "robots";
    robots.content = "noindex";
    const title = placement ? document.createElement("title") : null;
    if (title) title.textContent = "404: This page could not be found.";
    document.head.append(robots);
    if (title) {
      const appTitle = document.head.querySelector("title");
      if (placement === "first" && appTitle) document.head.insertBefore(title, appTitle);
      else document.head.append(title);
    }
    preload?.remove();
    return () => {
      robots.remove();
      title?.remove();
      if (preload) document.head.insertBefore(preload, document.head.querySelector('link[rel="stylesheet"]'));
    };
  }, [placement]);

  return (
    <div
      style={{
        fontFamily:
          '"Google Sans","Google Sans Fallback",system-ui,"Segoe UI",Roboto,Helvetica,Arial,sans-serif,"Apple Color Emoji","Segoe UI Emoji"',
        height: "100vh",
        textAlign: "center",
        display: "flex",
        flexDirection: "column",
        alignItems: "center",
        justifyContent: "center",
      }}
    >
      <div>
        <style
          dangerouslySetInnerHTML={{
            __html:
              "body{color:#000;background:#fff;margin:0}.next-error-h1{border-right:1px solid rgba(0,0,0,.3)}@media (prefers-color-scheme:dark){body{color:#fff;background:#000}.next-error-h1{border-right:1px solid rgba(255,255,255,.3)}}",
          }}
        />
        <h1
          className="next-error-h1"
          style={{
            display: "inline-block",
            margin: "0 20px 0 0",
            padding: "0 23px 0 0",
            fontSize: 24,
            fontWeight: 500,
            verticalAlign: "top",
            lineHeight: "49px",
          }}
        >
          404
        </h1>
        <div style={{ display: "inline-block" }}>
          <h2 style={{ fontSize: 14, fontWeight: 400, lineHeight: "49px", margin: 0 }}>
            This page could not be found.
          </h2>
        </div>
      </div>
    </div>
  );
}
