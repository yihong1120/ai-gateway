WITH RECURSIVE memberships(id) AS (
    SELECT group_id FROM group_member WHERE user_id=$1
    UNION SELECT g.parent_group_id FROM "group" g JOIN memberships m ON g.id=m.id WHERE g.parent_group_id IS NOT NULL
)
SELECT coalesce(m.user_id=$1,false) OR EXISTS (
    SELECT 1 FROM access_grant a WHERE resource_type='model' AND resource_id=m.id AND permission='read' AND
        ((principal_type='user' AND principal_id IN ($1,'*')) OR (principal_type='group' AND principal_id IN (SELECT id FROM memberships)))
), m.base_model_id FROM model m WHERE m.id=$2 AND (NOT $3::boolean OR m.is_active)
