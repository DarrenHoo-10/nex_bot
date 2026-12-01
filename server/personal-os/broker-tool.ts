import { toolFields } from "./tool-fields.ts";

// Providers must see every accepted field, not just an open-ended `action` object.
// Keep flat calls compatible; action-specific requirements/help stay in tool.search.
export const brokerDescription = "Use top-level fields. Discover actions with tool.search. Confirm effects only on success.";
export const brokerParameters = toolFields;
/** Exactly the declaration registered by the worker and counted in context budgets. */
export const brokerDeclaration = [{ name: "broker", description: brokerDescription, parameters: brokerParameters }];
