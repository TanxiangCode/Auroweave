/// <reference types="vite/client" />

/** 构建期由 vite.config.ts 从 package.json 注入的版本号（界面唯一来源，勿手写） */
declare const __APP_VERSION__: string;

declare module "*.vue" {
  import type { DefineComponent } from "vue";
  // eslint-disable-next-line @typescript-eslint/no-empty-object-type
  const component: DefineComponent<{}, {}, any>;
  export default component;
}
