"""Read CTS QPA results without treating empty or interrupted suites as passes."""
from collections import Counter
import re
import xml.etree.ElementTree as ET


def summarize_qpa(text: str) -> dict:
    cases = []
    errors = []
    for block in re.findall(r"#beginTestCaseResult[^\n]*\n(.*?)#endTestCaseResult", text, re.S):
        try:
            result = ET.fromstring(block.strip())
            status = result.find("Result")
            if result.tag != "TestCaseResult" or status is None:
                raise ValueError("missing test result")
            cases.append({"case": result.attrib["CasePath"], "status": status.attrib["StatusCode"]})
        except (ET.ParseError, KeyError, ValueError) as error:
            errors.append(str(error))
    started = len(re.findall(r"^#beginTestCaseResult\s", text, re.M))
    ended = len(re.findall(r"^#endTestCaseResult\s*$", text, re.M))
    complete = "#endSession" in text and started == ended == len(cases) and not errors
    counts = dict(Counter(case["status"] for case in cases))
    return {"complete": complete, "cases": cases, "counts": counts, "errors": errors,
            "passed": complete and bool(cases) and all(case["status"] == "Pass" for case in cases)}
