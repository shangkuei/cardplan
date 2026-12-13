UPDATE decision SET superseded_by = ?3
 WHERE id = ?1 AND plan_id = ?2 AND card_id IS NULL AND superseded_by IS NULL AND ?3 <> ?1
   AND EXISTS (SELECT 1 FROM decision b WHERE b.id = ?3 AND b.plan_id = ?2)
   AND NOT EXISTS (
         WITH RECURSIVE chain(id) AS (
           SELECT ?3
           UNION
           SELECT d.superseded_by FROM decision d JOIN chain c ON d.id = c.id
            WHERE d.superseded_by IS NOT NULL
         )
         SELECT 1 FROM chain WHERE chain.id = ?1)
