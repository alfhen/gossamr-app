import type { InputHTMLAttributes } from "react";

/** For text that must arrive as typed: searches, keys, ids, hosts and paths. WebKit otherwise corrects and capitalises it. */
export const VERBATIM = {
  autoComplete: "off",
  autoCorrect: "off",
  autoCapitalize: "off",
  spellCheck: false,
} as const satisfies InputHTMLAttributes<HTMLInputElement>;
