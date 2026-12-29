-- Trigger execution uses the privileges checked at trigger creation. These
-- functions are not callable entry points for any controller or importer.
REVOKE EXECUTE ON FUNCTION control.require_protection_seal(), control.grant_push_binding() FROM PUBLIC;
