/// Type-safe DOM helpers. This is the entire "framework."

/** Create an element with attributes and children. */
export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs?: Record<string, string>,
  ...children: (string | Node)[]
): HTMLElementTagNameMap[K] {
  const elem = document.createElement(tag);
  if (attrs) {
    for (const [k, v] of Object.entries(attrs)) {
      elem.setAttribute(k, v);
    }
  }
  for (const child of children) {
    elem.append(typeof child === "string" ? document.createTextNode(child) : child);
  }
  return elem;
}
