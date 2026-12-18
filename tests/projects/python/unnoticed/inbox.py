def folder(parts, urgent, paid):
    match parts:
        case [_, *_] if urgent or paid:
            return "front"
    return "back"
