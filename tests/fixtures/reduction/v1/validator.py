#!/usr/bin/env python3
"""Independent validator for nvim-mcp reduction record v1 JSON.

Usage:
  python3 tests/fixtures/reduction/v1/validator.py FILE [FILE...]
  python3 tests/fixtures/reduction/v1/validator.py --json FILE...

Exit codes: 0 valid, 1 invalid, 2 argument error.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

TRIAL_KINDS = {"same", "other", "pass", "invalid", "blocked", "cancelled", "budget"}
DECISIONS = {
    "both_same",
    "excluded",
    "flaky",
    "invalid",
    "blocked",
    "unproven",
    "accepted",
    "static_invalid",
}
STATUSES = {"proven", "unproven", "flaky", "budget_exhausted", "cancelled", "failed", "authorization_lost"}


def canonical_digest(manifest: dict) -> str:
    payload = json.dumps(manifest, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    return hashlib.sha256(payload.encode("utf-8")).hexdigest()


def validate_trial(trial: object, prefix: str, errors: list[str]) -> None:
    if not isinstance(trial, dict):
        errors.append(f"{prefix}: trial must be an object")
        return
    for field in (
        "trial_id",
        "kind",
        "signature",
        "report",
        "message",
        "elapsed_ms",
        "pid",
        "cleanup_ok",
        "cleanup",
        "cache",
        "reached_target",
        "step_ids",
    ):
        if field not in trial:
            errors.append(f"{prefix}: missing field {field}")
    if not isinstance(trial.get("trial_id"), str) or not trial.get("trial_id"):
        errors.append(f"{prefix}: trial_id must be a non-empty string")
    if trial.get("kind") not in TRIAL_KINDS:
        errors.append(f"{prefix}: invalid kind {trial.get('kind')!r}")
    if not isinstance(trial.get("elapsed_ms"), int) or trial.get("elapsed_ms") < 0:
        errors.append(f"{prefix}: elapsed_ms must be a non-negative integer")
    for field in ("cleanup_ok", "cache", "reached_target"):
        if not isinstance(trial.get(field), bool):
            errors.append(f"{prefix}: {field} must be boolean")
    if not isinstance(trial.get("step_ids"), list) or not all(isinstance(x, str) for x in trial.get("step_ids", [])):
        errors.append(f"{prefix}: step_ids must be an array of strings")
    signature = trial.get("signature")
    if signature is not None and not isinstance(signature, dict):
        errors.append(f"{prefix}: signature must be an object or null")
    if not isinstance(trial.get("cleanup"), dict):
        errors.append(f"{prefix}: cleanup must be an object")


def validate_record(record: object) -> list[str]:
    errors: list[str] = []
    if not isinstance(record, dict):
        return ["record must be a JSON object"]
    for key in record:
        if key not in ("manifest_digest", "manifest"):
            errors.append(f"unexpected top-level field {key}")
    manifest = record.get("manifest")
    digest = record.get("manifest_digest")
    if not isinstance(manifest, dict):
        return ["manifest must be an object"]
    if not isinstance(digest, str) or len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
        errors.append("manifest_digest must be 64 lowercase hex characters")
    else:
        actual = canonical_digest(manifest)
        if actual != digest:
            errors.append(f"manifest_digest mismatch: expected {digest}, computed {actual}")
    required = (
        "schema_version",
        "manifest_version",
        "run_id",
        "producer",
        "environment",
        "plan",
        "budget",
        "result",
        "mapping",
        "trials",
        "baseline_signature",
        "minimality",
        "cleanup",
        "redaction",
    )
    for field in required:
        if field not in manifest:
            errors.append(f"manifest: missing field {field}")
    if manifest.get("schema_version") != "1.0":
        errors.append(f"manifest: unsupported schema_version {manifest.get('schema_version')!r}")
    if manifest.get("manifest_version") != 1:
        errors.append("manifest: manifest_version must be 1")
    if not isinstance(manifest.get("run_id"), str) or not manifest.get("run_id"):
        errors.append("manifest: run_id must be a non-empty string")
    producer = manifest.get("producer")
    if not isinstance(producer, dict) or not all(isinstance(producer.get(k), str) and producer.get(k) for k in ("name", "version", "tool")):
        errors.append("manifest: producer requires name, version and tool strings")
    env = manifest.get("environment")
    if not isinstance(env, dict) or not all(isinstance(env.get(k), str) for k in ("os", "arch", "backend")):
        errors.append("manifest: environment requires os, arch and backend")
    if isinstance(env, dict):
        for field in ("rows", "cols"):
            if not isinstance(env.get(field), int):
                errors.append(f"manifest: environment.{field} must be integer")
    plan = manifest.get("plan")
    if not isinstance(plan, dict):
        errors.append("manifest: plan must be an object")
    else:
        for field in ("plan_id", "config_digest", "source"):
            if not isinstance(plan.get(field), str) or not plan.get(field):
                errors.append(f"manifest: plan.{field} must be a non-empty string")
        for field in ("plan_digest", "input_digest"):
            value = plan.get(field)
            if not isinstance(value, str) or len(value) != 64:
                errors.append(f"manifest: plan.{field} must be a 64-char digest")
        if plan.get("source") not in ("recording", "independent"):
            errors.append(f"manifest: invalid plan.source {plan.get('source')!r}")
    budget = manifest.get("budget")
    if not isinstance(budget, dict):
        errors.append("manifest: budget must be an object")
    else:
        for field in ("max_launches", "max_total_ms", "step_timeout_ms"):
            if not isinstance(budget.get(field), int) or budget.get(field) < 1:
                errors.append(f"manifest: budget.{field} must be a positive integer")
    result = manifest.get("result")
    if not isinstance(result, dict):
        errors.append("manifest: result must be an object")
        return errors
    status = result.get("status")
    if status not in STATUSES:
        errors.append(f"result: invalid status {status!r}")
    for field in ("proven", "budget_exhausted", "flaky", "cleanup_ok"):
        if not isinstance(result.get(field), bool):
            errors.append(f"result: {field} must be boolean")
    if result.get("proven") is True:
        if status != "proven":
            errors.append("result: proven requires status=proven")
        if result.get("flaky") is True:
            errors.append("result: proven cannot be flaky")
        if result.get("budget_exhausted") is True:
            errors.append("result: proven cannot be budget_exhausted")
        if result.get("cleanup_ok") is not True:
            errors.append("result: proven requires cleanup_ok=true")
        final = result.get("final_validation")
        if not isinstance(final, list) or len(final) != 3:
            errors.append("result: proven requires 3 final_validation trials")
        elif any(not isinstance(t, dict) or t.get("kind") != "same" for t in final):
            errors.append("result: proven requires final_validation kinds all same")
        minimality = result.get("minimality")
        if not isinstance(minimality, dict) or minimality.get("status") != "proven":
            errors.append("result: proven requires minimality.status=proven")
    if result.get("budget_exhausted") is True and status != "budget_exhausted":
        errors.append("result: budget_exhausted requires status=budget_exhausted")
    if result.get("flaky") is True and result.get("proven") is True:
        errors.append("result: flaky cannot be proven")
    if isinstance(result.get("minimality"), dict) and result["minimality"].get("global_minimal") is not False:
        errors.append("result: minimality must not claim global_minimal=true")
    cache = result.get("cache")
    if not isinstance(cache, dict) or not all(isinstance(cache.get(k), int) and cache.get(k) >= 0 for k in ("hits", "misses")):
        errors.append("result: cache requires non-negative integer hits and misses")
    trials_by_id: dict[str, dict] = {}
    for index, trial in enumerate(manifest.get("trials", []) if isinstance(manifest.get("trials"), list) else []):
        prefix = f"trials[{index}]"
        validate_trial(trial, prefix, errors)
        if isinstance(trial, dict) and isinstance(trial.get("trial_id"), str):
            if trial["trial_id"] in trials_by_id:
                errors.append(f"{prefix}: duplicate trial_id {trial['trial_id']!r}")
            trials_by_id[trial["trial_id"]] = trial
    for group_key in ("baseline_trials", "control_trials", "final_validation"):
        items = result.get(group_key, [])
        if not isinstance(items, list):
            errors.append(f"result: {group_key} must be array")
            continue
        for index, trial in enumerate(items):
            validate_trial(trial, f"result.{group_key}[{index}]", errors)
            if isinstance(trial, dict) and trial.get("trial_id") not in trials_by_id:
                errors.append(f"result.{group_key}[{index}]: trial not listed in manifest.trials")
    deletions = result.get("deletions", [])
    if not isinstance(deletions, list):
        errors.append("result: deletions must be array")
        deletions = []
    for index, record in enumerate(deletions):
        prefix = f"result.deletions[{index}]"
        if not isinstance(record, dict):
            errors.append(f"{prefix}: must be object")
            continue
        for field in ("group_id", "step_ids", "dependency_reason", "static_valid", "trials", "decision", "detail"):
            if field not in record:
                errors.append(f"{prefix}: missing field {field}")
        if record.get("decision") not in DECISIONS:
            errors.append(f"{prefix}: invalid decision {record.get('decision')!r}")
        if not isinstance(record.get("static_valid"), bool):
            errors.append(f"{prefix}: static_valid must be boolean")
        trials = record.get("trials", [])
        if not isinstance(trials, list):
            errors.append(f"{prefix}: trials must be array")
            trials = []
        for t_index, trial in enumerate(trials):
            validate_trial(trial, f"{prefix}.trials[{t_index}]", errors)
            if isinstance(trial, dict) and trial.get("trial_id") not in trials_by_id:
                errors.append(f"{prefix}.trials[{t_index}]: trial not listed in manifest.trials")
        if record.get("decision") == "static_invalid":
            if record.get("static_valid") is not False:
                errors.append(f"{prefix}: static_invalid requires static_valid=false")
            if trial_list := record.get("trials"):
                errors.append(f"{prefix}: static_invalid must not have trials")
            if not record.get("dependency_reason"):
                errors.append(f"{prefix}: static_invalid requires dependency_reason")
        if record.get("decision") in ("accepted", "excluded"):
            if not trials:
                errors.append(f"{prefix}: {record.get('decision')} requires measured trials")
    mapping = manifest.get("mapping")
    if not isinstance(mapping, dict):
        errors.append("manifest: mapping must be object")
    else:
        original = mapping.get("original_step_ids", [])
        final_ids = mapping.get("final_step_ids", [])
        fixed = mapping.get("fixed_step_ids", [])
        removed = mapping.get("removed_step_ids", [])
        if not isinstance(original, list) or not original or len(set(original)) != len(original):
            errors.append("mapping: original_step_ids must be unique non-empty array")
        if isinstance(original, list):
            for name, values in (("final_step_ids", final_ids), ("fixed_step_ids", fixed), ("removed_step_ids", removed)):
                if not isinstance(values, list):
                    errors.append(f"mapping: {name} must be array")
                elif not set(values) <= set(original):
                    errors.append(f"mapping: {name} contains unknown step ids")
            if isinstance(final_ids, list) and isinstance(removed, list):
                expected_removed = [step for step in original if step not in set(final_ids)]
                if sorted(removed) != sorted(expected_removed):
                    errors.append("mapping: removed_step_ids is not original minus final")
    baseline = manifest.get("baseline_signature")
    if baseline is not None:
        if not isinstance(baseline, dict):
            errors.append("baseline_signature must be object or null")
        elif baseline.get("kind") not in ("assertion", "exception", "timeout"):
            errors.append(f"baseline_signature: invalid kind {baseline.get('kind')!r}")
    minimality = manifest.get("minimality")
    if not isinstance(minimality, dict) or minimality.get("status") not in ("proven", "unproven"):
        errors.append("minimality must have status proven or unproven")
    cleanup = manifest.get("cleanup")
    if not isinstance(cleanup, dict) or not isinstance(cleanup.get("ok"), bool):
        errors.append("cleanup must contain boolean ok")
    redaction = manifest.get("redaction")
    if not isinstance(redaction, dict) or not isinstance(redaction.get("policy"), str):
        errors.append("redaction must contain policy string")
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description="Validate reduction record v1 JSON files")
    parser.add_argument("files", nargs="*")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    if not args.files:
        parser.error("at least one record path is required")
    report = []
    had_error = False
    for raw in args.files:
        path = Path(raw)
        errors: list[str]
        try:
            record = json.loads(path.read_text(encoding="utf-8"))
        except Exception as exc:  # noqa: BLE001
            errors = [f"cannot parse JSON: {exc}"]
        else:
            errors = validate_record(record)
        valid = not errors
        had_error = had_error or not valid
        report.append({"path": str(path), "valid": valid, "errors": errors})
    if args.json:
        print(json.dumps({"valid": not had_error, "results": report}, ensure_ascii=False, indent=2))
    else:
        for item in report:
            if item["valid"]:
                print(f"VALID {item['path']}")
            else:
                print(f"INVALID {item['path']}")
                for error in item["errors"]:
                    print(f"  - {error}")
    return 1 if had_error else 0


if __name__ == "__main__":
    sys.exit(main())
