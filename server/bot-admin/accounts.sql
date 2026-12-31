-- G owns the account directory. First retained sign-in is not a registration timestamp.
SELECT json_build_array(a.account_wid,a.is_internal,min(s.created_at),a.subject)
FROM control.account_route a
LEFT JOIN control.account_sessions s ON (s.wid,s.account_wid)=(a.wid,a.account_wid) AND s.created_at<:end_ms
WHERE a.state='active' AND NOT a.subject_deleted AND (a.signup_state IS NULL OR a.signup_state='ready')
GROUP BY a.account_wid,a.is_internal,a.subject;
