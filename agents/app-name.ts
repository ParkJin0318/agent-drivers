import { t } from "../protocol/i18n.ts";

const APP_NAME = /^[a-z0-9][a-z0-9-]*$/;
const DEFAULT_APP_NAME = "agent-drivers";

let current = DEFAULT_APP_NAME;

export function setAppName(name: string): void {
  if (!APP_NAME.test(name)) throw new Error(t("The app name takes only lowercase letters, digits and hyphens: {name}", { name }));
  current = name;
}

export function appName(): string {
  return current;
}
