from .models import User

def greet(user: User) -> str:
    return "hi " + user.name
