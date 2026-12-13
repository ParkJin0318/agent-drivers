import { z } from "zod";

type AdvertisedShape = Record<string, z.ZodType>;
type JSONObject = Record<string, unknown>;

function isJSONObject(value: unknown): value is JSONObject {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function advertisedShape(inputSchemaJSON: string): AdvertisedShape | null {
  let schema: unknown;
  try {
    schema = JSON.parse(inputSchemaJSON);
  } catch {
    return null;
  }
  if (!isJSONObject(schema) || !isJSONObject(schema.properties)) return null;
  const required = new Set(Array.isArray(schema.required) ? schema.required.filter((key) => typeof key === "string") : []);
  const shape: AdvertisedShape = {};
  for (const [key, property] of Object.entries(schema.properties)) {
    const meta = (isJSONObject(property) ? property : {}) as JSONObject;
    shape[key] = required.has(key)
      ? z.preprocess((value) => value, z.any()).meta(meta)
      : z.any().optional().meta(meta);
  }
  return shape;
}
