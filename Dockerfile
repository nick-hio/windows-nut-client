FROM python:3.14-slim
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1
RUN apt-get update && apt-get install -y --no-install-recommends openssh-client && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt && \
    groupadd --gid 10001 client && \
    useradd --uid 10001 --gid client --no-create-home --shell /usr/sbin/nologin client && \
    install -d -o client -g client /config
COPY client client
COPY config.example.yaml .
RUN chmod -R a+rX client config.example.yaml
USER 10001:10001
EXPOSE 8080
CMD ["uvicorn", "client.app:app", "--host", "0.0.0.0", "--port", "8080", "--no-proxy-headers"]
