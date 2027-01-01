-- Where an extension is asked. When an agent it is on for starts a turn or a session, the server asks it whether it
-- has anything to add, and hands its answer to the agent's runner. Without an address it is never asked: it only
-- reads. The secret goes with each question, so that the extension knows the server is asking. It is kept as it is,
-- since the server has to send it.
ALTER TABLE extension
    ADD COLUMN url    text CONSTRAINT extension_url_check CHECK (url ~ '^https?://[^[:space:]]+$' AND length(url) <= 512),
    ADD COLUMN secret text,
    ADD CONSTRAINT extension_address_check CHECK ((url IS NULL) = (secret IS NULL));
