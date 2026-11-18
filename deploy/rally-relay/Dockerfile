FROM python:3.13-alpine
RUN apk add --no-cache git ca-certificates
WORKDIR /app
COPY client.py verify_revision.py ./
CMD ["python3","client.py","work","--capability","verify","--journal","/data/verify.sqlite","--","python3","verify_revision.py","https://github.com/tyroneross/agent-rally-point.git"]
