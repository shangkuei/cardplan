SELECT token_id, via, request_hash, status, response, claim_hash
  FROM write_receipt WHERE write_id = ?1
