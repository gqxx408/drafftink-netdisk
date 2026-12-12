import type { InjectionKey } from "vue";
import type { NodeView } from "./types";

export const openContextMenuKey: InjectionKey<(x: number, y: number, node: NodeView) => void> =
  Symbol("open-drive-context-menu");
