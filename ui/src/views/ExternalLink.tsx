import type { AnchorHTMLAttributes, MouseEvent } from "react";
import { useOptionalBackend } from "../backend-context";
import { normalizeExternalUrl, openExternalUrl } from "../external-link";

export interface ExternalLinkProps extends Omit<
  AnchorHTMLAttributes<HTMLAnchorElement>,
  "href" | "target" | "rel"
> {
  href: string;
}

/**
 * External `http:` / `https:` link that opens via the desktop backend's OS browser opener instead
 * of relying on WebView2 popup navigation, while keeping a real `href` so right-click Copy Link
 * and keyboard/screen-reader semantics continue to work.
 */
export function ExternalLink({ href, onClick, onAuxClick, children, ...rest }: ExternalLinkProps) {
  const backend = useOptionalBackend();
  const safe = normalizeExternalUrl(href);
  if (safe === null) {
    return <span className={rest.className}>{children}</span>;
  }
  const open = () => {
    void openExternalUrl(safe, backend).catch((err) => {
      console.warn("Failed to open external URL:", err);
    });
  };
  const handleClick = (e: MouseEvent<HTMLAnchorElement>) => {
    onClick?.(e);
    if (e.defaultPrevented) return;
    e.preventDefault();
    open();
  };
  const handleAuxClick = (e: MouseEvent<HTMLAnchorElement>) => {
    onAuxClick?.(e);
    if (e.defaultPrevented || e.button !== 1) return;
    e.preventDefault();
    open();
  };
  return (
    <a
      {...rest}
      href={safe}
      target="_blank"
      rel="noopener noreferrer"
      onClick={handleClick}
      onAuxClick={handleAuxClick}
    >
      {children}
    </a>
  );
}
