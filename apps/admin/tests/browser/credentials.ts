export const browserTestCredentials = {
  viewer: "viewer-browser-secret",
  billing: "billing-browser-secret",
  operator: "operator-browser-secret",
  owner: "owner-browser-secret",
} as const;

export const fakeSapPort = 18080;
export const fakeSapUrl = `http://127.0.0.1:${fakeSapPort}`;
